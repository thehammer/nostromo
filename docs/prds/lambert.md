---
node_id: lambert
title: Lambert, the plan tree
grain: goal
status: framing
parent_id: null
priority: high
created: 2026-12-21
updated: 2026-12-22
tags: [lambert, archie, mother, perri, teri, mcp, planning]
---

# PRD: Turn every PRD into a tree of tasks small enough to succeed on the first run

**Author:** Ada
**Status:** Draft, 2026-12-21; revised 2026-12-22 (three times). Supersedes `docs/prds/plans-repository.md` (same day). The operator's brief settled four decisions (this Mac only; Mother workers read-only; markdown is the human surface; no SQLite) and posed five open questions. This PRD answers all five (see "Product calls in this PRD"). The first 2026-12-22 revision settled the one open question: hierarchical question escalation with per-node `framer_mode` configuration (criteria 43, 74–77). The second 2026-12-22 revision adds transcript lineage: a provenance graph layered on the plan tree, with an append-only event log, `lineage` front matter on framer-created nodes, and two new tools (`lambert.lineage`, `lambert.session_log`); criteria 78–83. The third 2026-12-22 revision adds summarized lineage nodes (ad hoc compression for long-lived plans, itself a node in the provenance graph) and requirement epochs (a `requirements_revised` event marks when requirements change; summaries and nodes tag which epoch they belong to; superseded-epoch nodes surface in `attention`); criteria 84–90.
**Source:** the operator, 2026-12-21, via the active session: replace the flat plan repository with a hierarchical planning system, where the node is the only primitive, a PRD is a root node, and a Mother job runs a leaf.
**Builds on:** `docs/prds/plans-repository.md` (kept: the tool style, host gate, worker read-only rule, derived linking, `attention`, backfill with propose/apply/undo, the Teri CLI); Archie's index for it, `.claude/plans/plans-repository.md`, whose checked corrections and bets B1–B6 still hold (none of its slices were enqueued); `docs/mcp/tools.md` (error style, dotted names).
**Surface:** a `lambert.*` MCP tool family on the daemon (seen by clients as `mcp__nostromo__lambert_*`); a `nostromo lambert` CLI for scripts; the front matter of every node file; the **framer**, a planning loop the operator starts on any node; Archie's, Ada's, Perri's and Teri's behaviour at named moments. No Mac, phone or TV screen.

> In one paragraph: every PRD is the root of a tree. The framer breaks a
> node into children, checks the children against each other for collisions,
> and keeps going until every leaf is a task one agent can finish in one
> session with no more research. A task cannot exist without a committed
> approach, and its siblings can read that approach. Only tasks go to Mother.
> When a job runs, fails or merges, its task's status changes, and so does
> every goal above it, so any subtree shows how far along it is. When a task
> fails, only that task is reframed. The ~60 PRDs that exist today become
> unframed roots on day one, with their Mother history already attached.

---

## Problem

Mother jobs fail, or ship the wrong thing, for reasons that were knowable before they started. A plan was too big for one session, so the worker ran out of context halfway. Two slices queued in parallel both edited the same dispatch table and the second PR conflicted. One slice renamed a type another slice was written against. Two slices took incompatible approaches to the same problem, and nobody noticed until review. Each failure costs a run, a fixup plan, and the operator's attention. Today the only defence is Archie, reading his own slice list by eye.

Planning is also flat. A PRD has an index plan and a dozen slice plans, all at one level, connected by prose ("P4 depends on P3"). Nothing checks that a slice is small enough to run, that it committed to an approach, or that it does not collide with its neighbours. When one slice fails, there is no way to say "replan this part" without rereading the whole index.

The question the earlier plans-repository PRD answered is still open too: the operator has about 60 PRDs and over a thousand plan files, and cannot ask "what is in flight, what is stuck on me, how far along is Apple Watch?" without opening files one at a time.

## Audience

One operator, and the agents that work for him.

- **The operator, starting a piece of work.** He has just approved a PRD with Ada. He wants to say "frame it", get back a tree he can read in two minutes, see which forks the framer could not decide on its own, decide them, and queue the ready tasks. Most of the time he is at his desk, in a Nostromo focus with Claudia or Archie.
- **The operator at the start of the day**, with Teri's briefing open. He wants to see what is stuck on him, what failed overnight, and how far along each active PRD is ("Apple Watch 9 of 14"), in ten lines, not sixty.
- **The operator after a failure.** A task failed overnight. He wants to reframe that task, and only that task, without touching the sibling work that is running.
- **Archie, as the framer.** He needs the node, its ancestors' committed approaches, and its siblings' committed approaches in one call, and a place to write children that refuses a "task" that is not really one.
- **Mother's workers (Cody, Redd, Marty).** They read their task node. They never write to the tree.
- **Perri**, approving a hand-opened PR: one call ties it to its task.
- **Teri's briefing script**, which cannot call MCP: one CLI command for the board.

All PRDs live on this Mac, in the nostromo checkout, and most are not under version control. Anything that writes to them writes to files with no history behind them.

## Today (read from `main` at `b6ebe2c8`, 2026-12-21)

- **PRDs:** 27 in `docs/prds/` (counting this one) and 35 in `.claude/prds/`. Only `plans-repository.md` and this PRD begin with front matter. The rest begin with a `#` heading and a prose `**Status:**` line.
- **Plans:** 13 in `docs/plans/` and about 1,066 in `.claude/plans/`. A plan names its PRD in prose. Slice dependencies are prose.
- **The plans repository was planned, not built.** Archie split it into P1–P8 (`.claude/plans/plans-repository*.md`); none were enqueued. Those plans are superseded by whatever Archie plans for this PRD, though most of their findings carry over.
- **Mother** copies a plan into its own store at enqueue; the original path is not recorded. It has no "merged" state; a job carries a PR URL, and PR state has to come from GitHub. Mother's workers already start with no nostromo MCP server. (All three checked by Archie, 2026-12-21.)
- **Linking history by content works for about 9 in 10 jobs.** Archie's spike: of 888 nostromo jobs whose plan copy still exists, 802 match a current plan file byte for byte or by first heading.
- **Teri's morning briefing is a bash script.** It cannot call an MCP tool.
- **Tool naming:** daemon tools are dotted (`mother.enqueue_job`) and seen by clients as `mcp__nostromo__mother_enqueue_job`. This PRD names `lambert.list` and so on.

---

## The experience

### The node is the only thing

Everything in Lambert is a **node**. A PRD is a node with no parent: a **root**. A goal Archie breaks a PRD into is a node. A task Mother runs is a node. There is no separate "PRD record", "plan record" or "job record" in Lambert; jobs and PRs are links on nodes.

Every node is a markdown file the operator can open in any editor. For a root, that file **is the PRD**: its front matter is the node, its body is the PRD prose. For every other node, Lambert creates the file and `lambert.get` returns its path. A hand edit to any node file is seen by the very next tool call. Files are the only store of record: there is no database to fall out of step with them.

A node has one of two **grains**:

- **`goal`**: has children, or will have once framed. Every root is a goal.
- **`task`**: a leaf small enough for one coding agent in one session, with nothing left to decide. Only tasks go to Mother.

### Node front matter

```yaml
---
node_id: apple-watch.pair-through-phone   # required. unique; never renamed, never reused
title: Pair the watch through the phone   # required. one line
grain: task                               # required. goal | task
status: ready                             # required. framing | ready | blocked | in-progress | done | abandoned
parent_id: apple-watch                    # required. null for a root
after: [apple-watch.watch-signing-key]    # optional. siblings that must be done before this starts
blocked_on: []                            # optional. "operator" while a decision waits on him
blocked_reason: null                      # required when blocked_on has "operator". the question, in one line
approach:                                 # required on a task; optional on a goal
  summary: Phone relays the pairing code over the existing device channel; no new transport.
  commits_to:                             # constraints a sibling may rely on
    - The watch never talks to the daemon directly during pairing.
  touches:                                # files this work expects to change, repo-relative
    - src/devices/pairing.rs
    - src/devices/pairing_tests.rs
  interfaces:
    changes: [DevicePairingRequest]       # names this work adds, changes, renames or removes
    uses: [DeviceChannel]                 # names this work depends on staying as they are
  constraints_read: [apple-watch.watch-signing-key, apple-watch]  # whose commitments were in force
  committed_at: 2026-12-21
done_when: A watch shows "Paired" within 10 s of the operator approving it on the phone.  # required on a task
conflicts_with: [apple-watch.watch-settings-sync]   # siblings a conflict was recorded with
resolution:                               # how each recorded conflict was handled
  - with: apple-watch.watch-settings-sync
    kind: reorder
    detail: settings sync runs after pairing; both edit pairing.rs
    at: 2026-12-21
framer_mode: stop_and_ask                 # optional. stop_and_ask | pick_and_record. default: stop_and_ask. inherited by descendants unless overridden
lineage:                                  # set by the framer when it creates this node; absent on hand-created nodes
  session_id: frmr-20261221-apple-watch-a3f2
  event_index: 47                         # index of the node_created event in that session's log
  epoch: 1                                # requirement epoch in force when this node was created; absent until the first requirements_revised event is written
superseded_by: null                       # set when abandoned in favour of another node
mother_jobs: []                           # explicit links (tasks, and unframed roots)
prs: []                                   # explicit links
plan_docs: []                             # optional. plan files written for this node
priority: high                            # roots only. high | medium | low | someday
tags: [ios, devices]                      # roots only
created: 2026-12-21
updated: 2026-12-21
---
```

Rules a reader can check:

- **Ids.** A root's `node_id` equals its file name (`docs/prds/apple-watch.md` is `apple-watch`). Every other node's id starts with its root's id and a dot (`apple-watch.pair-through-phone`), so a job description or a log line says which PRD it serves. Ids are kebab-case after the dot, unique across the repository, and never change. A node never moves to another tree.
- **`after` names siblings only.** A node is not `ready` until every node in its `after` is `done` (or `abandoned` with a `superseded_by` that is done).
- **Superseded is abandoned with a successor.** There is no `superseded` status. A superseded PRD is `abandoned` with `superseded_by`, as `plans-repository` is now.
- **Unknown keys are kept** on every write and ignored on read.
- **The body is never touched by the tools**, except when a tool creates the node. A root's prose `**Status:**` line stays as narrative history; front matter is what machines read.

### What each status means

| Status | A task | A goal |
|---|---|---|
| `framing` | Not yet committed to an approach. The framer owes it work. | Has no children yet, or has a child still `framing`. Nothing runs or frames on its own: `framing` means "waiting to be framed", and a `frame_run` on the node says whether anything is working on it now. |
| `ready` | Committed, every `after` done, no unresolved conflict, no live job. Mother may take it. | At least one task beneath it is `ready` and none is running. |
| `blocked` | Waiting on a sibling in `after`, on the operator, or on a failed job. `blocked_on` says which. | Every unfinished child is blocked, or the goal itself waits on the operator. |
| `in-progress` | A linked Mother job is queued, running or awaiting input, or it succeeded and its PR is open. | Some work beneath it has started and not all of it is done. |
| `done` | Its linked PR merged (or its job succeeded with no PR). | Every child is `done` or `abandoned`, and at least one is `done`. |
| `abandoned` | Will not be built. | Will not be built. |

**Who sets what.**

- **A task's status follows its job.** When a linked job is enqueued, starts, fails, succeeds, or its PR merges, the task's status changes without anyone calling anything. A failed job leaves the task `blocked` with `blocked_on: ["job:<id>"]`; a retry that starts moves it back to `in-progress`.
- **A goal's status follows its children**, by the precedence: all done (or abandoned, at least one done) → `done`; any child in progress or done → `in-progress`; any child framing → `framing`; any child ready → `ready`; otherwise `blocked`. Two exceptions are declared and win over the roll-up: a goal the operator or Ada marked `blocked` on `operator`, and a goal marked `abandoned`.
- **A goal with no children** (an unframed root) keeps the status it was given. Jobs linked straight to it count as activity, but nothing changes its status automatically.
- **The file says what the tools say.** When a status changes, the node's file is updated at the next tool call that reads the tree. A person opening any node file sees the same status `lambert.get` reports, as of the last call.

### How far along

Every goal carries `progress`: tasks `done` beneath it, out of all tasks beneath it that are not abandoned. "Apple Watch 9 / 14" is the same number at every level: a sub-goal's numbers add up to its parent's. An unframed root has `progress: null` (it has no tasks to count), not 0 %.

### What a task is: the trivial gate

A node may be a **task** only if it passes the gate. Lambert enforces the gate on every write that creates a task or turns a node into one, and refuses with `not_trivial`, listing every test that failed:

1. **An approach is committed.** `approach.summary` is non-empty, and `committed_at` is set.
2. **It touches few files.** `approach.touches` lists at least 1 and at most `TASK_MAX_FILES` files. The constant is Archie's to set and Redd's to test against; it is named, not hidden, and the operator can see its value in `lambert.get`'s `gate` block. (My expectation is two, enough for code plus its test, but that is his call.)
3. **It does one thing.** `done_when` is exactly one behaviour, written so a person or a test can check it.
4. **Nothing is left to find out.** A task has no `blocked_on: operator` and no open question in its body.

Two things are judgment and stay with the framer: "a competent agent could do it in one session" and "no further research". The gate makes the judgment visible and refuses the cases that are plainly not trivial. A framer that cannot get a node through the gate has to decompose it instead. That is the forcing function: **every node either decomposes into children or commits to an approach.** A goal may also commit to an approach (and must, when a sibling's approach conflicts with it semantically; see below). A task always does.

### Approaches are commitments siblings can read

An approach, once committed, is a constraint on every sibling of the node and on every descendant of those siblings. Siblings read each other's approaches through `lambert.get` with `include_context: true`, which returns, for the node asked about:

- each ancestor's committed approach, nearest first;
- each sibling's committed approach (or "not committed");
- the conflicts already recorded among the siblings, with their resolutions.

When the framer commits an approach, it records in `constraints_read` whose commitments were in force at that moment. If any of those approaches later changes, every node that read it carries the attention reason `approach_changed_upstream` until it is reframed or re-committed. Nobody has to remember who depended on what.

Changing a committed approach takes a `reason` (kept in history). Changing the approach of a task with a live job is refused (`job_active`).

### The conflict graph

When a goal has children, those children can collide. `lambert.conflicts` on the goal shows every collision among its children. There are three kinds:

| Kind | When | How it is found |
|---|---|---|
| `file` | Two siblings' `touches` share a file. | Recomputed from the nodes on every call. |
| `interface` | One sibling `changes` a name another sibling `uses`. | Recomputed from the nodes on every call. For siblings that are goals, Lambert looks one level deeper: a collision between any child of A and any child of B is reported as an A–B conflict, with the child pair named in `via`. |
| `semantic` | Two siblings take approaches that cannot both be true ("poll for it" and "push it"). | Only the framer can judge this. It records the conflict on both nodes, and it persists there. |

**The graph is rebuilt every time it is asked for; only the judged part is stored.** File and interface conflicts follow mechanically from the approaches, and the approaches change (by reframing, or by the operator's own hand edit). A stored copy would go stale without anyone noticing; a recomputed one cannot. At this scale it costs nothing. Semantic conflicts cannot be recomputed. They are judgments, so they live on the nodes (`conflicts_with`) next to their resolutions, where a person can read them.

**Every conflict must be resolved before the work it touches can start.** A child with an unresolved conflict is never `ready`, and the framer never frames below a level whose children still have one. The resolutions (`lambert.resolve`):

- **`reorder`**: one sibling runs first. The other gets it in `after`.
- **`merge`**: the two become one new node. Both originals become `abandoned` with `superseded_by` naming the new one.
- **`resolution_node`**: a new sibling settles the shared ground first (for example, "rename the type, nothing else"). Both get it in `after`.
- **`accept`**: the collision is harmless (two tasks append to the same list in different places). It needs a `reason`. Allowed for `file` conflicts only. An interface or semantic conflict is never waved through.

For a semantic conflict, the framer must first get **both** sides to commit an approach, and only then resolve. `lambert.resolve` on a semantic conflict where either side has no committed approach returns `approach_required`.

A resolution that cannot apply is refused: reordering or merging a sibling that is `in-progress` or `done` returns `already_started`; a reorder that would create a cycle in `after` returns `cycle`.

### The framer

The framer is a loop with a fixed shape. The operator, or an agent, starts it on one node with `lambert.frame`. For that node, it:

1. **Reads the node in context**: its body (for a root, the PRD), its ancestors' approaches, its siblings' approaches and conflicts.
2. **Decides the grain.** If the node can pass the trivial gate, it commits an approach and becomes a task. Done.
3. **Otherwise decomposes it** into children, each with a title, a body, and either a committed approach or `framing` status.
4. **Builds the conflict graph** among the new children, and resolves each conflict (reorder, merge, insert a resolution node, or accept a harmless file overlap). For a semantic conflict, it forces both sides to commit before resolving.
5. **Emits events as it goes.** Every significant action — starting the run, creating a node, decomposing a goal, detecting a conflict, resolving one, raising a question, answering one, committing an approach, auto-deciding a fork — is written to the session's transcript event log before the framer moves on. See "Transcript lineage".
6. **Stops and asks when it cannot decide.** If a semantic fork is not settled by the PRD or any ancestor's approach, and both sides are defensible, the framer does not guess. It marks the parent `blocked` on `operator`, writes the question in `blocked_reason` as a choice between named options, and goes on framing every other part of the tree that does not depend on that answer. (See the one open question.)
7. **Recurses** into each child that is still `framing`, down to the requested depth.

**What the operator sees.**

- `lambert.frame` returns at once with a `run_id`. Framing takes minutes, not seconds.
- By default the run **proposes**: it writes nothing and ends with a proposal (the subtree it would create, the conflicts it found, how it would resolve each one, the questions it has for him). The session that started the run is told when it finishes.
- He reads the proposal, answers or overrides, and calls `lambert.frame { "node_id": ..., "apply": "<proposal_id>" }`. That writes **exactly** the subtree he was shown. The framer does not run again, so what lands is what he read.
- `apply_immediately: true` skips the review and writes as it goes. It is for reframing a single failed task, where a proposal round-trip is overhead.
- `depth` defaults to `1` (decompose this node into children, no further). `depth: "all"` frames until every leaf is a task, or blocked on the operator.

**Replanning.** `lambert.frame` on a node that already has children, or on a failed task, **reframes** it. Only that subtree changes:

- Children that are `done` or `in-progress` are kept as they are.
- Children still `framing`, `ready` or `blocked` may be replaced. A replaced node becomes `abandoned` with `superseded_by`.
- A failed task may stay a task with a new approach, or become a goal with children. Its failed job stays linked, as history.
- Nothing outside the subtree is written. If the new approach differs from the old one, siblings that read the old one carry `approach_changed_upstream`. That is a flag, not an edit.

Reframing a task with a live job returns `job_active`; reframing a `done` node returns `already_done`. A second run on a node, or on any ancestor or descendant of a node, that already has a run in progress returns `frame_run_active` with the other run's id.

#### Questions and escalation

When a framer at any node hits a fork it cannot settle from the PRD or its ancestors' approaches, it does not surface the question directly to the operator. It packages a **question object** — what it needs to know, the context it has, and the named options it sees — and passes it to its **parent framer**.

The parent framer may answer the question if it has sufficient context (the goal's approach commits to a direction, or the goal the child serves makes one option the only defensible one). If it can, framing of the blocked subtree resumes in the same run without operator involvement. If it cannot, the question escalates to the next parent, and so on up the chain. Only a question that reaches the **root framer** — the one running on the PRD node itself — is surfaced to the operator. That question becomes `blocked_reason` on the blocked node, and the root carries `blocked_on_operator`.

The intent: a question raised by a leaf task should almost never reach the operator. The sub-goal, the goal, and the PRD each have the opportunity to resolve it first from the broader context they already hold.

**Configuration.** Every node may carry `framer_mode: stop_and_ask | pick_and_record` (default `stop_and_ask`). A node inherits the nearest ancestor's `framer_mode` unless it declares its own, so configuring a subtree is one field on its root. When a framer runs under a `pick_and_record` node and hits an unresolved fork, it picks the option it judges better, writes the choice and rejected option in `approach.pick_reason`, and flags the node `auto_decided` rather than raising a question. Nothing is blocked; framing continues. The same configuration is available at every level — an operator might set the top-level PRD to `stop_and_ask` while letting one sub-goal run `pick_and_record` for low-stakes internal choices.

An `auto_decided` node is not blocked. The root above it carries `attention: auto_decided` so the operator can find and review automatic choices without being interrupted during framing.

#### Sub-framing

The framer is **recursive by invocation**, not by loop. When `lambert.frame` runs at `depth: "all"`, it decomposes the target node into children — but each goal child gets its own `lambert.frame` call, its own `run_id`, and its own framing context. That child invocation can itself spawn sub-invocations for its goal children, and so on. The hierarchy emerges from the content — how many levels of decomposition the material demands — not from a depth parameter or a configuration knob.

A goal node produced by one framer invocation can always be framed by a separate, subsequent invocation. The two are independent: different `run_id`s, different session event logs, different proposals. `lambert.frame` on a goal that already has `framing` children resumes framing for them; it does not re-run their parent's decomposition step.

This model is what makes question escalation work: a child framer that hits a fork it cannot settle pauses and passes the question upward. Because it is a separate invocation, it can be suspended while its parent continues framing other subtrees. When the parent resolves the question (or escalates it further), the child resumes with the answer in hand.

### Transcript lineage

Every framing run emits a **transcript event log** — an append-only sequence of typed events written as the framer works. The log lives in Lambert's own store (not in Claude Code session files), because session files are not structured for point references, the framer needs to write events as it runs, and event IDs must be stable across time.

**Event log schema.** Each event:
```json
{
  "session_id": "frmr-20261221-apple-watch-a3f2",
  "index": 47,
  "event_type": "node_created",
  "timestamp": "2026-12-21T14:33:12-06:00",
  "payload": { "node_id": "apple-watch.pair-through-phone", "parent_id": "apple-watch", ... }
}
```
Event types: `run_started`, `node_created`, `node_decomposed`, `conflict_detected`, `conflict_resolved`, `question_raised`, `question_answered`, `approach_committed`, `auto_decided`, `run_ended`, `requirements_revised`, `lineage_summary_created`.

**Lineage in node front matter.** Every node created by the framer carries a `lineage` block: `{ session_id, event_index }` pointing to its `node_created` event. A node created by hand via `lambert.node_create` carries no `lineage` field. The `lineage` field is set once, at creation, and never changed.

**Questions and answers carry references.** A question object (see "Questions and escalation") carries a `lineage` pointing to its `question_raised` event. When the operator answers at the root framer level, the answer is recorded as a `question_answered` event in that session's log, and the question's `resolved_at` reference points there. Future framing sessions see the full answered-question context by walking the reference chain — no need to read a full session transcript.

**Retrofitted nodes have natural ancestry.** A node added months after a PRD was first framed is created in its own session, with its own event log. Its `lineage` reference points into that log. Its parent's `lineage` points into the original framing session. Walking `lineage` → `parent_id.lineage` → grandparent's `lineage` reconstructs the full causal chain in event order across sessions, as if the node were always there. The ancestry is structural (via `parent_id` and `lineage`), not chronological.

**Tracing lineage.** `lambert.lineage` on any node returns the chain of transcript events across all sessions that led to its existence: its own `node_created` event, then its parent's, and so on up to the root, each with the surrounding context events from the same session (the `node_decomposed` event, conflicts detected and resolved, questions raised and answered) that illuminate why each creation happened. A node with no `lineage` appears in the chain with `lineage: null`. Epoch boundaries appear as first-class markers in the chain wherever a `requirements_revised` event falls between two nodes' creation events. By default the chain replaces any `lineage_summary` segments with their summary text; `expand: true` inlines the full events the summary compressed.

#### Lineage summaries

The event log for a long-lived plan can grow without bound. The framer handles this via **lineage summaries**:

- A `lineage_summary` event in the log compresses a contiguous segment of prior events into a compact summary text. It carries `covers_from: { session_id, event_index }` and `covers_through: { session_id, event_index }` pointing to the range it covers.
- The summary is itself a node in the provenance graph: it has its own `lineage` reference (pointing to the `lineage_summary_created` event), so the act of compression is traceable.
- **Context pressure trigger.** When the framer detects it is approaching a token threshold (a named constant, `LINEAGE_SUMMARY_THRESHOLD`), it creates a summary automatically before continuing.
- **On demand.** `lambert.summarize_lineage` creates a summary at any time.
- **Traversal.** `lambert.lineage` returns summaries as opaque segments by default. With `expand: true`, summaries are inlined as the full event sequence they compressed. This lets a future session choose: fast (summary fits in context) or complete (full chain, expensive).

#### Requirement epochs

Requirements change. When they do, the old lineage is not wrong — it is prior context, still causally valid, now superseded in scope. Lambert models this explicitly:

- Writing a `requirements_revised` event to the event log starts a new **requirement epoch**. The event's payload includes a human-readable description of what changed and why.
- Each epoch is numbered from 1 (epoch 0 is the period before any `requirements_revised` event). The root node carries the current epoch number in its front matter as `current_epoch`.
- Lineage summaries tag `epoch_range: { from, through }` to say which epochs they cover.
- Each node created by the framer carries `lineage.epoch` — the epoch in force when it was created. If that epoch is earlier than the root's `current_epoch`, the node carries `attention: epoch_superseded`.
- `lambert.lineage` shows epoch boundaries as first-class markers — a named section break with the `requirements_revised` event's description — wherever an epoch change falls in the causal chain.
- Epochs are informational, not gating. An `epoch_superseded` node is not blocked; it is flagged so the operator can decide whether to reframe it in light of the new requirements.

### Execution

- **Only tasks go to Mother.** Archie enqueues `ready` tasks. Every job description carries one line, `Node: <node_id>`, near the top, and asks that the PR body carry the same line.
- **Linking is automatic.** A job whose description carries `Node: <id>` is linked to that node. A PR opened by a linked job is linked to the same node. Jobs from before Lambert are linked by matching their plan copy against plan files listed on a node (byte-identical first; otherwise by unique first heading). Derived links show up in `lambert.get` exactly like explicit ones, marked `linked_via` (`job_description`, `plan_doc`, `mother_job`, `front_matter`), and are never written to files.
- **Mother is not gated.** Enqueueing a task that is not `ready`, or a job with no `Node:` line, still works. Lambert flags it (`status_drift`, or the job simply stays unlinked).
- **Explicit links to goals.** A Mother job or PR can be linked by hand to a goal with **no** children (an unframed root, during the transition). Linking one to a goal that has children returns `not_a_task`: once a goal is framed, work hangs off its tasks.
- **First-try record.** Every goal reports `first_try: { tasks_run, succeeded_first_try }` over the tasks beneath it: how many tasks have had a job, and how many of those were done by their first job. This is the number Lambert exists to move.

### The tools

Daemon tools, dotted, in the house style of `docs/mcp/tools.md`. Errors are `{ "error": "<code>", "detail": "..." }`. Every write changes only front matter (or creates a file), sets `updated` to today's date in America/Chicago, and returns the node as `lambert.get` would.

On any host other than this Mac, every `lambert.*` tool returns `not_on_this_host`, with `detail` naming the host that has the tree.

#### `lambert.list`

**Input** (all optional):
```json
{
  "status": ["in-progress", "blocked"],
  "grain": "task",
  "tag": "devices",
  "priority": ["high"],
  "blocked_on_operator": true,
  "include_closed": false,
  "depth": 0,
  "flat": false
}
```

- **By default it lists roots only** (`depth: 0`), open ones (not `done` or `abandoned` unless `include_closed`). That is the board: about 60 rows today, each with its progress. A tree of every node would be thousands of lines and answer no one's question.
- `depth: n` nests each root's descendants `n` levels down under `children`; `depth: "all"` nests the whole tree.
- `flat: true` ignores `depth` and returns every node in the repository that matches the filters, at any level, each with `ancestors` (ids and titles, root first). This is the "what can I queue right now?" query: `{ "flat": true, "grain": "task", "status": "ready" }`.
- Filters combine with AND, and apply at every level returned.

**Output** (one row; nested rows have the same shape):
```json
{
  "as_of": "2026-12-21T09:14:03-06:00",
  "nodes": [
    {
      "node_id": "apple-watch",
      "title": "Nostromo on Apple Watch",
      "grain": "goal",
      "status": "in-progress",
      "parent_id": null,
      "priority": "high",
      "tags": ["ios", "devices"],
      "path": "/Users/hammer/Code/nostromo/docs/prds/apple-watch.md",
      "progress": { "done": 9, "total": 14 },
      "first_try": { "tasks_run": 11, "succeeded_first_try": 8 },
      "activity": { "jobs_active": 1, "jobs_awaiting": 0, "jobs_failed": 1, "prs_open": 2, "prs_merged": 9, "last_activity_at": "2026-12-20T16:02:11-06:00" },
      "ready_tasks": 2,
      "attention": ["job_failed"],
      "problems": []
    }
  ],
  "unregistered": [
    { "path": "/Users/hammer/Code/nostromo/.claude/prds/github-relay.md", "reason": "no_front_matter" }
  ]
}
```

- **Order** (at every level): blocked on the operator first, then priority (high, medium, low, someday, unprioritised), then most recent activity. Children with `after` relations are listed in an order that respects them.
- **`attention`**, any of:
  - `blocked_on_operator`: the node, or the framer working under it, waits on a decision from him.
  - `job_failed`: a linked job's latest state is failed (for a goal: any task beneath it).
  - `job_awaiting`: a linked job waits on input.
  - `unresolved_conflict`: its children have a conflict with no resolution.
  - `approach_changed_upstream`: an approach it read has changed since.
  - `stale`: `in-progress` with no job, PR or framing activity for 14 days.
  - `status_drift`: the declared status contradicts the links (a task `ready` with a running job not linked by `Node:`; a node `done` with a live job; a hand-edited status the roll-up disagrees with).
  - `ready_to_ship`: an **unframed** root that is `in-progress`, has at least one merged PR, and has no active job or open PR. (A framed goal becomes `done` by itself.)
  - `auto_decided`: the framer (running under a `pick_and_record` node) made at least one automatic choice beneath this node. The choice is in `approach.pick_reason` on the node where it was made.
  - `epoch_superseded`: this node's `lineage.epoch` is earlier than the current epoch on its root, meaning it was designed under a requirements revision that has since been superseded. The node may need reframing.
- **Problems are visible, never silent.** A covered PRD with no front matter, or with front matter that does not parse, is listed under `unregistered` with the reason. A node file whose parent does not exist is listed with problem `orphan`. Other problems: `node_id_mismatch`, `duplicate_node_id`, `after_not_sibling`, `after_cycle`, `task_has_children`, `job_missing`, `plan_doc_missing`. A node with a problem is still listed. No node file is ever absent from both `nodes` and `unregistered`.

#### `lambert.get`

**Input:** `{ "node_id": "apple-watch.pair-through-phone", "include_context": true, "include_body": true, "depth": 1 }`

Returns every field of the list row, plus: every front-matter field; `blocked_on` with the computed entries added (siblings in `after` not yet done, failed jobs); `body` (or `prd_body` for a root) when `include_body` is true, the default for the node asked about and never for its descendants; `children` to `depth`; `context` (above) when `include_context` is true; `gate` (`TASK_MAX_FILES` and, for a task, which gate tests it passes); `frame_run` (the latest run on this node: `run_id`, state `running | proposed | applied | needs_operator | failed`, started and finished times, and when proposed, the proposal); the links (`mother_jobs`, `prs`, `plan_docs`, each with `linked_via` and live state); and `history` (the last 20 tool writes to this node: when, by whom, what).

Errors: `not_found` (with the closest id in `detail` when one is within an edit distance of 2), `invalid_args`.

#### `lambert.node_create`

Creates a node. For a child: `parent_id` and the node's fields; Lambert creates its file and returns the node with its path. For a root: the path of an existing PRD file without front matter, plus its fields; Lambert adds the front matter.

Refusals: `parent_not_found`; `parent_is_task` (a task cannot have children; reframe it instead); `parent_has_live_job`; `not_trivial` (grain `task` failing the gate, with every failed test listed); `duplicate_node_id`; `id_not_in_tree` (a child id that does not start with its root's id); `invalid_args`.

#### `lambert.node_update`

Changes any front-matter field except `node_id`, `parent_id` and links. A status change through this tool is a **declaration**: allowed for `blocked` on operator, `abandoned` (with optional `superseded_by`), and for unframed roots, any status. Declaring `done` on a node with a live job returns `jobs_active` (unless `force: true`, recorded in history as forced). Declaring a status the roll-up disagrees with is allowed and flagged `status_drift`. Changing a committed approach requires `reason`. Turning a goal into a task re-runs the gate; turning a goal with children into a task returns `task_has_children`.

Errors: `not_found`, `invalid_args`, `not_trivial`, `jobs_active`, `job_active`, `reason_required`, `write_conflict`, `not_permitted`.

#### `lambert.node_link` and `lambert.node_unlink`

`node_id` plus at least one of `mother_job`, `pr` (full URL or `owner/repo#N`, stored as the URL), `plan_doc`. Idempotent (`changed: false`). An unknown job returns `job_not_found`; a missing plan file, `plan_doc_not_found`; a job or PR on a goal with children, `not_a_task`. Unlink removes explicit links only; on a derived link it returns `derived_link`, naming what it was derived through.

#### `lambert.register`

Validates one node file now, with every problem listed by field (`front_matter_invalid` with `problems: [{ field, detail }]`). Never writes. Registration is never required: a valid file is a node whether or not anyone calls this.

Errors: `not_covered`, `not_found`, `duplicate_node_id`, `front_matter_invalid`.

#### `lambert.frame`

**Input:** `{ "node_id": "apple-watch", "depth": 1 }`; or `{ "node_id": "apple-watch", "apply": "<proposal_id>" }`; or `{ "node_id": "...", "depth": "all", "apply_immediately": true }`.

**Output:** `{ "run_id": "...", "state": "running" }` at once. The result arrives on the node's `frame_run`, and the calling session is notified when the run ends.

Errors: `frame_run_active`, `job_active`, `already_done`, `proposal_stale` (the subtree changed since the proposal was made; nothing is written), `not_found`, `not_permitted`.

#### `lambert.conflicts`

**Input:** `{ "node_id": "apple-watch" }` (a goal).

**Output:** every conflict among its children:
```json
{
  "conflicts": [
    {
      "between": ["apple-watch.pair-through-phone", "apple-watch.watch-settings-sync"],
      "kind": "file",
      "detail": { "files": ["src/devices/pairing.rs"] },
      "via": null,
      "source": "computed",
      "resolution": { "kind": "reorder", "first": "apple-watch.pair-through-phone", "at": "2026-12-21" }
    }
  ],
  "unresolved": 0
}
```

`source` is `computed` (file, interface) or `recorded` (semantic). `via` names the descendant pair for a conflict found one level down. Errors: `not_found`, `not_a_goal`.

#### `lambert.resolve`

**Input:** `{ "node_id": "<parent goal>", "between": [a, b], "kind": "reorder | merge | resolution_node | accept", ... }` with `first` (reorder), the new node's fields (merge, resolution_node), or `reason` (accept). Records the resolution on both nodes and returns the updated conflict list. A semantic conflict can also be **recorded** here (`"kind": "record_semantic"`), for an operator who sees one the framer missed.

Errors: `no_such_conflict`, `approach_required`, `already_started`, `cycle`, `accept_not_allowed` (on interface or semantic), `not_trivial` (a merged or inserted task failing the gate), `write_conflict`, `not_permitted`.

#### `lambert.backfill`

See "Backfill" below.

#### `lambert.lineage`

**Input:** `{ "node_id": "apple-watch.pair-through-phone", "expand": false }`

Returns the full causal chain for the node: transcript events across all framing sessions that led to its existence, from the node itself back to the root. Each entry:
```json
{
  "node_id": "apple-watch.pair-through-phone",
  "lineage": { "session_id": "frmr-20261221-apple-watch-a3f2", "event_index": 47, "epoch": 1 },
  "event": { "event_type": "node_created", "timestamp": "...", "payload": { ... } },
  "context_events": [
    { "index": 44, "event_type": "node_decomposed", "payload": { ... } },
    { "index": 45, "event_type": "conflict_detected", "payload": { ... } },
    { "index": 46, "event_type": "conflict_resolved", "payload": { ... } }
  ]
}
```
`context_events` are earlier events in the same session that explain why the node was created (the decomposition of its parent, any conflicts detected among its siblings, questions raised and answered before it was committed). The chain continues up through `parent_id`. A node with no `lineage` appears with `lineage: null` and no `context_events`.

**Epoch markers.** Wherever a `requirements_revised` event falls between two consecutive entries in the chain, Lambert inserts an epoch boundary marker: `{ "marker": "epoch_boundary", "epoch": N, "description": "..." }`. These are first-class entries in the returned array, not annotations.

**Summaries.** By default, any compressed segment appears as a single entry with `{ "summary": "...", "covers_from": ..., "covers_through": ..., "covers_epochs": [...] }`. With `expand: true`, the summary entry is replaced by the full event sequence it compressed.

Errors: `not_found`, `session_not_found` (a referenced session log was deleted; the chain is returned up to that point, with the missing session noted).

#### `lambert.session_log`

**Input:** `{ "session_id": "frmr-20261221-apple-watch-a3f2", "event_types": ["question_raised", "question_answered"], "from_index": 0 }`

Returns the event log for one framing session, optionally filtered by event type or starting index. Useful for reviewing the full reasoning of a framing run, or finding all questions raised and how (and where) each was answered.

Errors: `session_not_found`.

#### `lambert.summarize_lineage`

**Input:** `{ "node_id": "apple-watch.pair-through-phone", "through_event": { "session_id": "...", "event_index": 120 } }`

Creates a lineage summary compressing the event log for the node's ancestry up to `through_event` (or up to the most recent event if omitted). The summary is written to the event log as a `lineage_summary_created` event and is itself traceable (it has its own `lineage` reference). Returns the summary entry as it would appear in `lambert.lineage` output.

Use when: a session is approaching context limits and needs a compact representation of past framing history; or when preparing to hand a long-lived plan to a new framing session and want to reduce its startup cost.

Errors: `not_found`, `session_not_found`, `through_event_not_found`, `already_summarized` (the range is already fully covered by an existing summary; the existing summary is returned).

### The CLI, for scripts

`nostromo lambert list [--json] [the same filters as lambert.list]` prints what `lambert.list` returns. It exists because Teri's briefing is a bash script. It returns exit code 0 with the board, or non-zero with one line on stderr when the daemon cannot be reached or this is not the host that has the tree.

### Writes never lose a hand edit

- A tool write changes only the front-matter block. The body is byte-identical before and after. Key order, comments and unknown keys survive.
- If a file changed on disk between the moment the tool read it and the moment it would write, the write does not happen and the caller gets `write_conflict`. A status roll-up that hits a conflict is retried at the next call; it never overwrites.
- A framer apply that writes several files either writes all of them or, if any would conflict, none (`write_conflict`, naming the file).

### Who may write

Every session with the `nostromo` MCP server may read. Writes are open to interactive sessions, Archie, Ada, Perri, Teri, and the framer. **A Mother job's own session (Cody, Redd, Marty) may not write**: its write calls get `not_permitted`. A worker that marks its own task done is the error this tree exists to prevent. Its task's status follows its job without the worker doing anything. History records the writer of every change, with the framer's writes recorded as `framer`.

### Integration contracts

**Ada (writing a PRD).** Every new PRD starts with root-node front matter: `grain: goal`, `status: framing`, or `blocked` with `blocked_on: [operator]` and the blocking question in `blocked_reason` while a blocking decision is open. She calls `lambert.register` after writing. When the operator answers, the session that recorded the answers clears the block.

**Archie (framing, planning, enqueueing).** Archie is the framer. Before framing, he reads the node with context. If it is blocked on the operator, he frames nothing under the blocked part and says which question blocks it. He enqueues only `ready` tasks, each job description carrying `Node: <node_id>`. A plan file he writes for a node is linked to it with `plan_doc`.

**Perri (approving).** Perri does not merge; the operator does. When Perri records an approve verdict on a hand-opened PR whose body carries `Node: <node_id>`, she links the PR to that node. PRs opened by Mother jobs are linked already.

**Teri (morning briefing).** The briefing opens with a **Plans** section built from `nostromo lambert list --json` (roots, open). In order:
1. **Blocked on you:** roots, or the framer under them, waiting on the operator: title and the question, one line each.
2. **Needs a look:** `job_failed`, `job_awaiting`, `unresolved_conflict`, `approach_changed_upstream`, `stale`, `status_drift`, `ready_to_ship`, each in words ("a task failed overnight", "two tasks collide, unresolved", "quiet for 16 days", "everything merged: mark done?").
3. **In flight:** remaining `in-progress` roots with progress and what is moving ("Apple Watch 9/14, 1 running, 2 ready").
- At most 10 lines in all, most urgent first, then "and N more in flight". One closing line if any PRD is unregistered. If the CLI fails, one line says so and the rest of the briefing continues.

### Backfill: today's PRDs become unframed roots

The 62 PRDs in `docs/prds/` and `.claude/prds/` become root nodes. Visions do not. Nothing is framed by the backfill: framing an old PRD into children is a later, deliberate step, one root at a time.

**Propose, then apply, then (if needed) undo**, as in the earlier PRD:

1. `lambert.backfill {}` writes nothing. For every covered file without valid front matter, it returns the front matter it would add, the **evidence** for each inferred value, and `confidence: "needs_review"` where the evidence is weak.
2. `lambert.backfill { "apply": true, "overrides": { "push-relay": { "superseded_by": "push-direct-apns" } } }` writes exactly the proposals plus overrides, and returns a `backfill_id`. A proposal that is still invalid after overrides is written, reported under `warnings`, and listed under `unregistered` afterwards. One bad file does not block 60 good ones.
3. `lambert.backfill { "undo": "<backfill_id>" }` restores every touched file to its exact prior bytes, except a file changed since (reported, left alone).

**Inference:**

| Field | Source, in order |
|---|---|
| `node_id` | file name |
| `title` | the `#` heading, with a leading "PRD:" removed |
| `grain`, `parent_id` | always `goal`, `null` |
| `status` | `abandoned` (with `superseded_by` if a successor is named) when the Status line says superseded or abandoned; else `done` when every job linked by content is succeeded with its PR merged and none is active; else `in-progress` when any job is linked; else `blocked` on operator when the Status line says decisions are open or "not ready for Archie" and no later decisions section settles them; else **`framing`** |
| `blocked_reason` | "Decisions open in the PRD" plus the section heading that lists them |
| `created`, `updated` | earliest and latest date in the header lines; else the file's modification date |
| `priority`, `tags` | never inferred |
| `plan_docs` | plan files in `docs/plans/` and `.claude/plans/` whose header names this PRD's path |

**Why `framing`, not `ready`, for roots with nothing in flight.** `ready` means "Mother may take this". The flat "what can I queue?" query (`grain: task, status: ready`) must never return a PRD nobody has broken down. `framing` says what is true: this needs framing. It does not mean anything is framing it. Nothing frames on its own, and `frame_run` is empty until someone calls `lambert.frame`. Unframed `framing` roots do not carry an attention reason, so the briefing is not flooded with 40 "needs framing" lines.

---

## Acceptance criteria

### Nodes and files

1. A covered PRD file whose front matter has every required field with valid values appears in the next `lambert.list` as a root, with no call to `lambert.register`.
2. A hand edit to any node file's front matter (for example `priority: low` to `high`) is reflected in the very next `lambert.list` or `lambert.get`.
3. A covered PRD with no front matter appears under `unregistered` with `no_front_matter`; one with unparseable front matter, a missing required field, or a value outside its allowed set appears there with a reason naming the field. No covered file is ever absent from both `nodes` and `unregistered`.
4. A root whose `node_id` differs from its file name carries `node_id_mismatch`. A child whose id does not start with its root's id and a dot is refused at creation with `id_not_in_tree`.
5. Two node files with the same `node_id` are both listed with `duplicate_node_id`, and every write tool called for that id returns `duplicate_node_id` and changes neither file.
6. A node file whose `parent_id` names no existing node is listed with problem `orphan`. An `after` entry that is not a sibling carries `after_not_sibling`; a cycle in `after` carries `after_cycle` on every node in it.
7. `lambert.get` on any node returns a `path`, and that file exists and opens as markdown whose front matter matches what `lambert.get` reports.
8. There is no `superseded` status: a node with `status: superseded` is invalid. `abandoned` with `superseded_by` is valid.

### The trivial gate

9. `lambert.node_create` with grain `task` and no `approach.summary`, or no `committed_at`, returns `not_trivial` naming that test.
10. A task whose `approach.touches` is empty, or lists more than `TASK_MAX_FILES` files, is refused with `not_trivial`, and the detail states the limit. `lambert.get` reports the limit's value in `gate`.
11. A task without exactly one `done_when` behaviour is refused with `not_trivial`.
12. A task with `blocked_on` containing `operator` is refused with `not_trivial`.
13. A `not_trivial` refusal lists **every** failed test, not only the first, and writes nothing.
14. Creating a child under a task returns `parent_is_task`; turning a goal with children into a task returns `task_has_children`.

### Status

15. When a job carrying `Node: <id>` for a `ready` task is enqueued, the next `lambert.get` on that task shows `in-progress`, with no `lambert.*` write call made by anyone. After that call, the task's file says `in-progress`.
16. When that job fails, the task shows `blocked` with `blocked_on` containing `job:<id>`, and the root above it carries `job_failed`. When the job is retried and starts, the task shows `in-progress` again.
17. When the job's PR merges, the task shows `done`. A job that succeeds without a PR leaves its task `done`.
18. A goal's status follows the precedence: all children done or abandoned (at least one done) → `done`; else any in progress or done → `in-progress`; else any framing → `framing`; else any ready → `ready`; else `blocked`. Declared `blocked` on `operator` and declared `abandoned` override the roll-up.
19. When the last task under a framed root becomes `done`, every goal on the path to the root becomes `done` at the next call, and each file says so.
20. An unframed root's status is never changed by a job event.
21. A task whose `after` siblings are not all done is `blocked`, with those siblings in `blocked_on`; it becomes `ready` at the next call after the last of them is done.
22. Declaring `done` through `lambert.node_update` on a node with a live job returns `jobs_active` listing the job ids, and changes nothing. With `force: true` it succeeds and history records the force.
23. A hand-edited status that contradicts the roll-up or the links is listed with `status_drift`.

### Progress and first-try

24. A goal's `progress.total` equals the number of non-abandoned tasks beneath it, at any depth. `progress.done` equals how many of those are `done`. For every goal, its children's `done` and `total` sum to its own.
25. An unframed root reports `progress: null`.
26. `first_try.tasks_run` counts tasks beneath the goal that have had at least one job. `first_try.succeeded_first_try` counts those whose first linked job ended `done` without a retry or a second job.

### Approaches and context

27. `lambert.get` with `include_context: true` returns every ancestor's approach (nearest first), every sibling's approach or "not committed", and the recorded conflicts among the siblings.
28. Changing a committed approach without `reason` returns `reason_required`. On a task with a live job, it returns `job_active`.
29. After node A's approach changes, every node whose `constraints_read` names A carries `approach_changed_upstream` until its own approach is re-committed.

### Conflicts and resolution

30. Two siblings whose `touches` share a file appear in `lambert.conflicts` on their parent as a `file` conflict naming the shared files, with `source: "computed"`, and without anyone recording it.
31. A sibling whose `interfaces.changes` names something another sibling's `interfaces.uses` names appears as an `interface` conflict.
32. For two sibling goals A and B, a `file` or `interface` conflict between a child of A and a child of B appears as an A–B conflict with `via` naming the child pair.
33. Editing a node's `touches` by hand so a conflict no longer holds makes it disappear from the next `lambert.conflicts`. Nothing stale remains.
34. A `semantic` conflict appears only once it is recorded (by the framer or by `record_semantic`), with `source: "recorded"`, and it persists across calls and daemon restarts.
35. A node with an unresolved conflict is never `ready`, and its parent carries `unresolved_conflict`.
36. `reorder` puts the first node in the other's `after`. `merge` creates one node and leaves both originals `abandoned` with `superseded_by` naming it. `resolution_node` creates a sibling and puts it in both nodes' `after`. `accept` with a `reason` marks a file conflict resolved. Each records the resolution on both nodes.
37. `accept` on an interface or semantic conflict returns `accept_not_allowed`. Resolving a semantic conflict where either side has no committed approach returns `approach_required`. Reorder or merge involving an `in-progress` or `done` node returns `already_started`. A reorder that would create an `after` cycle returns `cycle`.

### The framer

38. `lambert.frame` returns a `run_id` and `state: "running"` within 2 seconds, whatever the depth.
39. A run started without `apply_immediately` writes no file. It ends with `frame_run.state` `proposed` (or `needs_operator`, or `failed` with a reason), and the session that started it is notified when it ends.
40. `lambert.frame` with `apply: <proposal_id>` writes exactly the nodes, approaches, conflicts and resolutions in that proposal, and starts no new framing. If any node in the subtree changed since the proposal, it returns `proposal_stale` and writes nothing.
41. Every task in a proposal or an applied run passes the trivial gate. Every set of siblings in it has zero unresolved `file` and `interface` conflicts. Every recorded semantic conflict in it has both sides committed and a resolution, unless its parent is `blocked` on `operator`.
42. With `depth: 1`, a run creates children of the target node only. With `depth: "all"`, every leaf it creates is a task, or sits under a node `blocked` on `operator`.
43. When the framer at any node cannot settle a semantic fork, it packages a question and passes it to its parent framer. Each parent framer in the chain either answers the question (causing the blocked subtree to resume framing in the same run) or escalates it further. Only a question that reaches the root framer is surfaced to the operator: the blocked node shows `blocked_on: [question:<id>]` with `blocked_reason` holding the question object, and the root carries `blocked_on_operator`. Sibling subtrees that do not depend on the answer continue framing in the same run. Under a `pick_and_record` node, no question is raised at that level or below it; the framer auto-decides instead (criterion 78).
44. Reframing a node changes no file outside its subtree. Children that are `done` or `in-progress` are unchanged. Replaced children are `abandoned` with `superseded_by`. Siblings that read the old approach carry `approach_changed_upstream` when the approach changed.
45. Reframing a failed task keeps its failed job linked. The task either has a new committed approach, or becomes a goal whose children each pass the gate or are `framing`.
46. Framing a task with a live job returns `job_active`; framing a `done` node returns `already_done`. Starting a run on a node whose ancestor or descendant has a run in progress returns `frame_run_active` with that run's id.
47. **Ambitious bet:** `lambert.frame { "depth": "all" }` on a mid-sized PRD (Apple Watch is the reference) produces a proposal in which every task passes the gate, no conflicts are unresolved, and the operator, reading it, would enqueue it without restructuring. Lambert's thesis is that a framer forced to commit and check siblings produces plans that run. If proposals routinely need hand surgery, the framer is a slower Archie, not a better one.
48. A goal node produced by one framer invocation can be framed by a separate subsequent invocation: different `run_id`, independent proposal, independent event log. `lambert.frame` on a goal that already has `framing` children resumes them without re-decomposing the parent.

### Linking and execution

49. A Mother job whose description contains `Node: <id>` appears in that node's `lambert.get` with `linked_via: "job_description"`, and no node file is modified by the link.
50. A PR opened by a linked job appears on the same node with `linked_via: "mother_job"` and its live state (`open`, `merged`, `closed`).
51. Linking a Mother job or PR to a goal that has children returns `not_a_task`. Linking one to a goal with no children succeeds.
52. A job or PR linked both explicitly and by derivation appears once, as `front_matter`. `node_unlink` on a derived-only link returns `derived_link`.
53. `lambert.list { "flat": true, "grain": "task", "status": "ready" }` returns every ready task in the repository, each with its `ancestors` from the root down, and no goal.

### `lambert.list` and `lambert.get`

54. With no arguments, `lambert.list` returns open roots only, with no `children`. `depth: n` nests n levels; `depth: "all"` nests the whole tree.
55. Filters combine with AND and apply at every level returned. `include_closed: true` adds `done` and `abandoned` nodes.
56. Rows are ordered: blocked on the operator, then priority (high to someday, then unprioritised), then latest activity. Siblings tied by `after` are listed with the earlier one first.
57. `attention` holds exactly the applicable reasons from the eight defined. `ready_to_ship` appears only on unframed roots.
58. `lambert.list` with no arguments returns within 1 second over the seeded repository. `lambert.list { "depth": "all" }` returns within 2 seconds with 1,000 nodes.
59. `lambert.get` on an unknown id returns `not_found`, naming the closest id within an edit distance of 2.

### Writes and permissions

60. After any tool write, the bytes after the closing `---` of every touched file are unchanged, and front-matter key order, comments and unknown keys are preserved.
61. If a file changes on disk after a tool has read it and before it writes, the tool returns `write_conflict` and the file keeps the other change. A framer apply that would conflict on any file writes no file.
62. Every successful write sets `updated` to today's date in America/Chicago, and appears in the node's `history` with time, writer and change.
63. A write tool called from a Mother job's own session returns `not_permitted` and changes nothing. The same call from an interactive session succeeds.
64. Every `lambert.*` tool on a host other than this Mac returns `not_on_this_host`, with `detail` naming this Mac.
65. `nostromo lambert list --json` prints the same nodes `lambert.list` returns for the same filters, and exits non-zero with one stderr line when the daemon cannot be reached.

### Backfill

66. `lambert.backfill {}` writes nothing. It returns one proposal per covered file without valid front matter, and lists files that have it under `skipped`.
67. Every proposal has `grain: goal`, `parent_id: null`, evidence for `status`, `created` and `updated`, no `priority`, no `tags`, and `confidence: "needs_review"` wherever status came from anything weaker than an explicit phrase.
68. On the current files: `push-relay` is proposed `abandoned`; `apple-watch` is proposed with both `apple-watch-index.md` and `watch-index.md` in `plan_docs`; a PRD with open blocking decisions is proposed `blocked` on `operator`; a PRD with no plans and no jobs is proposed `framing`; no proposal is `ready`.
69. Apply writes exactly the proposals plus overrides; every body is byte-identical. Undo restores exact prior bytes, except files changed since, which are reported and left alone. Re-proposing after an apply proposes nothing for the files written.
70. **Ambitious bet:** immediately after the apply, with no link calls, at least 9 in 10 historical nostromo Mother jobs whose plan copy still exists appear on a root, with their PRs. Archie measured 802 of 888 by content. The first board should be true on day one, not after weeks of agents remembering to link.

### Integration

71. Every job Archie enqueues for a node has the line `Node: <node_id>` in its description. Archie enqueues no task that is not `ready`.
72. Asked to frame or plan under a node `blocked` on `operator`, Archie writes nothing beneath the blocked part, names the node, and quotes its `blocked_reason` question. If the operator provides an answer in the same session, Archie records it on the node (clearing the block) and continues framing the previously blocked subtree.
73. After Perri records an approve verdict on a hand-opened PR carrying `Node: <id>`, that PR is linked to the node.
74. The briefing's Plans section shows the three groups in order, at most 10 lines, words for each attention reason, progress as "done/total" for in-flight roots, and "and N more" when truncated. With nothing open it says "Nothing in flight". With the CLI failing it is one line, and the rest of the briefing is unaffected.

### Question escalation

75. A question object has the fields: `question_id` (unique within the run), `what` (one line naming what the framer needs to settle), `context` (the framer's reasoning for why it cannot decide), `options` (at least two, each with a `label` and a one-line `summary`), `escalated_from` (the `node_id` where the question arose), `escalated_at`. Every question that reached the root framer and was not answered in-chain appears in the run result.
76. When a parent framer answers a child's escalated question because an ancestor approach or the goal body settles it, framing of the blocked subtree resumes in the same run. The answered question does not appear in the run result, and no node is left `blocked` for it.
77. `framer_mode` is a per-node field (`stop_and_ask` or `pick_and_record`; default `stop_and_ask`). A node inherits the nearest ancestor's `framer_mode` unless it declares its own. `lambert.node_update` may set `framer_mode` on any node. Setting it on a goal does not retroactively change its existing children's declared `framer_mode`.
78. Under a `pick_and_record` node, when the framer auto-decides a fork, the deciding node carries `attention: auto_decided`, the choice and rejected option are recorded in `approach.pick_reason`, and the event appears in the node's history. The root above it carries `attention: auto_decided` in `lambert.list`. The operator may reframe the node to overturn it; `approach.pick_reason` and the history entry are preserved after a reframe, as prior context.

### Transcript lineage

79. Every framing run writes an event log in Lambert's own store. The log is append-only: existing events are never modified or deleted by any tool.
80. Every node created by the framer carries a `lineage` block (`session_id`, `event_index`) pointing to its `node_created` event in that session's log. A node created by `lambert.node_create` carries no `lineage` field. The field, once set, is never changed by any tool write.
81. `lambert.lineage` on any node returns a chain from the node to the root, one entry per ancestor, each with its `event` and `context_events` from the same session. A node with no `lineage` appears in the chain with `lineage: null` and no `context_events`. The chain is complete even when sessions span different dates.
82. `lambert.session_log` on a valid session id returns its event log. With `event_types` filtered, it returns only matching events. With `from_index`, it starts there. With a deleted session, it returns `session_not_found`.
83. When a question reaches the root framer and the operator provides an answer, a `question_answered` event is written to that session's log. The question object's `resolved_at` points to that event. `lambert.lineage` on the blocked node walks through to the answer event, so the full decision context is recoverable without reading a session transcript.
84. **Ambitious bet:** `lambert.lineage` on a node framed months after its parent was created returns a chain that reads as continuous ancestry — the parent's original `node_created` event, its context events, and the new node's creation event in its own session — with no gap or discontinuity visible to a reader of the chain.

### Lineage summaries and requirement epochs

85. When the framer detects it is approaching `LINEAGE_SUMMARY_THRESHOLD` tokens of event-log context, it creates a `lineage_summary_created` event before continuing. The summary covers all events up to that point and carries `covers_from` and `covers_through` references. Framing continues without interruption.
86. `lambert.summarize_lineage` on any node returns a summary entry with `covers_from`, `covers_through`, `covers_epochs`, and summary text. Calling it a second time on a range already covered returns `already_summarized` with the existing summary, and writes no new event.
87. `lambert.lineage` on a node whose ancestry includes a lineage summary returns the summary as a single compact entry by default. With `expand: true`, that entry is replaced by the full event sequence it compressed. Both forms return a structurally valid chain.
88. The lineage summary entry itself has a `lineage` reference pointing to its `lineage_summary_created` event. `lambert.lineage` on the summary's own synthetic node id returns that event as the entry's `event`. The compression act is traceable.
89. Writing a `requirements_revised` event (via `lambert.node_update` with a `requirements_revised` payload on the root node, or via the framer) increments the root's `current_epoch` and records the event in the event log with a human-readable description of what changed.
90. After a `requirements_revised` event, every node whose `lineage.epoch` is earlier than the root's `current_epoch` carries `attention: epoch_superseded` in `lambert.list` and `lambert.get`. Nodes without a `lineage.epoch` (hand-created or pre-epoch) never carry `epoch_superseded`.
91. `lambert.lineage` on a node whose ancestry spans a `requirements_revised` event includes an epoch boundary marker in the chain at the point the epoch changed. The marker is a first-class entry with `epoch`, `description`, and the timestamp of the `requirements_revised` event. The epoch number in each surrounding entry's `lineage` block is consistent with the boundary.

## In scope

- The node schema above; nodes as markdown files; roots as the PRD files in `docs/prds/` and `.claude/prds/`.
- The trivial gate, with `TASK_MAX_FILES` as a named constant.
- Status roll-up from jobs to tasks, and from tasks to every goal above them; progress and first-try counts.
- The conflict graph: file and interface conflicts recomputed, semantic conflicts recorded; the four resolutions.
- The framer: propose, apply a proposal, apply immediately, depth, reframing a subtree, hierarchical question escalation, per-node `framer_mode`.
- The `lambert.*` tools listed, and the `nostromo lambert list` CLI.
- Derived linking by `Node:` line, by job, and by plan-copy content for history.
- Ada's, Archie's, Perri's and Teri's contracts above.
- The backfill of the existing PRDs as unframed roots: reviewable, undoable.
- Transcript lineage: an append-only event log per framing session; `lineage` front matter on framer-created nodes; `lambert.lineage` and `lambert.session_log` tools.
- Lineage summaries: ad hoc compression on context pressure and on demand via `lambert.summarize_lineage`; summaries as traceable provenance nodes; `expand: true` on `lambert.lineage`.
- Requirement epochs: `requirements_revised` event; `epoch` in node `lineage` front matter; `epoch_superseded` attention reason; epoch boundary markers in `lambert.lineage`.

## Out of scope

- **Framing the backfilled roots.** Backfill makes roots. Framing each into children is the operator's choice, one root at a time, after this ships.
- **Automatic framing.** Nothing frames on its own: not on PRD creation, not on job failure. A failed task is flagged; reframing it is one call, not a reflex.
- **Lambert enqueueing jobs.** No `lambert.enqueue`. Archie enqueues through Mother as today; Lambert links and follows.
- **Gating Mother.** `mother.enqueue_job` is never refused because a task is not ready.
- **Moving nodes between parents or trees.** Ids encode the tree. Restructuring is a reframe (replace, with `superseded_by`), not a move.
- **Dependencies across trees.** `after` names siblings only. A PRD that depends on another PRD says so in prose.
- **A screen.** No Mac pane, phone tab or TV tile. The tree lives in tool answers and the briefing first.
- **Visions.** Not roots, not work items.
- **PRDs in other repositories.** Carefeed and other repos are not covered. A job in another repo still links to a nostromo node through its `Node:` line.
- **Editing PRD bodies, or committing files.** No tool rewrites prose. Lambert never runs git.
- **Archie's plan files as nodes.** They stay linkable (`plan_docs`); they do not become nodes.

## Product risks

- **The gate becomes theatre.** A framer can satisfy "≤ N files, one `done_when`" with a task that is still too big ("touches: [src/mcp/tools/mod.rs]"; "done when: the feature works"). The gate catches the plainly non-trivial, not the subtly so. The real check is `first_try`: if framed tasks do not succeed on the first run noticeably more often than today's slices, the gate is not working, whatever it accepts.
- **Over-decomposition.** A framer rewarded for small tasks will make 40 tasks where 8 would do, each with overhead (a job, a PR, a review). Watch PR counts per root. A tree whose tasks are mostly one-line diffs is as wrong as one whose tasks fail.
- **Declared interfaces are only as good as the framer's honesty.** Interface conflicts are found from what the approach says it changes and uses. A task that renames a type without declaring it slips through. The conflict graph is a floor, not a proof.
- **Too many questions.** If the framer stops for the operator on every fork, framing becomes an interview. If it never stops, it guesses on his behalf. The open question below is exactly this dial.
- **Status written into PRD files.** Roll-ups write the status line in front matter of root PRD files when it changes. He may have a file open in an editor when that happens. The write-conflict rule protects his edit. A reload prompt in his editor is the cost.
- **A wrong backfill becomes truth.** Most PRD files have no history and he will skim a 60-row table. Mitigated as before: no inferred priority or tags, evidence and `needs_review` on weak inferences, exact undo.

## Product calls in this PRD

Each answers one of the brief's open questions, or fills a gap. Each can be overturned; none blocks Archie.

1. **The trivial threshold** is a gate of four checkable tests (committed approach; 1 to `TASK_MAX_FILES` files; exactly one `done_when`; no open operator question) plus the framer's judgment for "one session, no research". Archie sets `TASK_MAX_FILES`.
2. **`approach` is structured, in front matter**: a one-line summary, the commitments siblings may rely on, the files it touches, the interfaces it changes and uses, whose commitments it read, and when it was committed. Siblings read it through `lambert.get` with context. Structure is what lets file and interface conflicts be computed rather than judged.
3. **The conflict graph is recomputed, except for semantic conflicts, which persist on the nodes.** What can be derived is derived, so it never goes stale. What only judgment can find is written down where a person can read it.
4. **Backfilled roots are `framing`, never `ready`** (or `done`, `abandoned`, `in-progress`, `blocked` on evidence). `ready` is reserved for "Mother may take it". `framing` carries no attention reason, so it does not flood the briefing.
5. **`lambert.list` shows roots by default**, with `depth` to nest and `flat` to query across levels.
6. **A task is `done` when its PR merges**, not when its job succeeds. A succeeded job with an open PR is still in progress: unmerged work is not done work.
7. **Goal status rolls up automatically, including to `done`.** The earlier PRD never set `shipped` automatically. In a framed tree, "every task merged" is exactly what done means, so asking would be noise. Unframed roots still never become done on their own.
8. **The framer proposes by default and applies the exact proposal.** Framing writes many files that have no version history; the operator should see the tree before it exists. `apply_immediately` is there for the small case: reframing one failed task.
9. **`accept` exists, for file conflicts only.** Without it, every pair of tasks that both add a line to a shared dispatch table would have to be serialised. With it limited to files, an interface or semantic clash can never be waved through.
10. **No `superseded` status.** Superseded is `abandoned` with `superseded_by`, which keeps the six statuses from the brief.
11. **Mother jobs may link to unframed roots.** Until a root is framed, work keeps hanging off it as it does today. Once framed, work hangs off tasks.

## Open questions

None. The operator settled the one open question on 2026-12-22: when a framer at any node cannot decide a semantic fork, questions escalate up the framer chain (child → parent → … → root framer → operator), not directly to the operator. Each parent framer may answer before it escalates further. `framer_mode: stop_and_ask | pick_and_record` is a per-node configuration, inheritable, that applies at every level of the tree. See "Questions and escalation" and criteria 43, 74–77.
