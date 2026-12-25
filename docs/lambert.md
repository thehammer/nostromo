# Lambert: the plan tree

Lambert is a hierarchical plan tree. Every PRD is a **root node**; the work beneath it is a tree of **goal** and
**task** nodes, each a markdown file with front matter. A task's status follows its Mother job, a goal's status rolls up
from its children, and the computed status is written back into the files. `lambert.list` is the operator's board.

This is the operator's guide. The behaviour is specified in `docs/prds/lambert.md`; the tool table is in
`docs/mcp/tools.md` ("Lambert").

## Where the code lives

All Lambert logic (schema, validation, status, gate, conflicts, writes, history) is in the public crate `lambert-core`
in `github.com/thehammer/lambert`. Nostromo holds **no Lambert rule**: `src/lambert_host/` translates Nostromo's facts
(Mother jobs, cached pull-request states, plan files) into the crate's types, guards the calls and wires them to the
daemon. If a rule looks wrong, the fix is a change in the lambert repo and a new pin.

### Bumping the `lambert-core` rev

`Cargo.toml` pins the crate by git `rev`, the way Hudson and Jonesy are pinned:

```toml
lambert-core = { git = "https://github.com/thehammer/lambert", rev = "<full 40-character sha>" }
```

1. Get the SHA of lambert `main`: `git ls-remote https://github.com/thehammer/lambert refs/heads/main`.
2. Put the **full SHA** in the `rev` of the `lambert-core` line. Never use `branch =` or `path =`.
3. Refresh the lockfile and test in the sandbox:
   `rwx sandbox exec -- cargo update -p lambert-core`, then `rwx sandbox exec -- cargo test`.

A tool whose operation has not landed in the pinned crate answers `not_implemented`; when the crate gains it, a rev bump
is all the daemon needs. The write tools (`node_create`, `node_update`, `node_link`, `node_unlink`, `resolve`,
`backfill`) are live.

## Nodes and where the files live

- A **root** is a PRD file: `<root>/docs/prds/<id>.md` or `<root>/.claude/prds/<id>.md` (not recursive; `docs/visions`
  is never read). Its id is its file name.
- Every other node is `<root>/.claude/lambert/nodes/<root_id>/<node_id>.md`, one flat folder per tree, created by
  Lambert. `.claude/` is gitignored, so child nodes never reach the public repo. Lambert never runs git.
- `<root>` is `[lambert] root` in `~/.config/nostromo/config.toml`; the default is `<code_root>/nostromo`.
- The files are the only store. Every tool call lists the covered folders and `stat`s each file; a parse is reused only
  while `(mtime, len)` is unchanged, so a hand edit is seen at the next call.
- A PRD with no (or invalid) front matter is not a node: it is listed under `unregistered` with the reason
  (`no_front_matter`, ...). `lambert.backfill` proposes front matter for them.

### Front matter

Required on every node: `node_id`, `title`, `grain` (`goal` | `task`), `status`, `parent_id` (`null` on a root).
Also used: `after` (siblings that must be done first), `blocked_on` / `blocked_reason` (a question waiting on the
operator), `approach` (required on a task: `summary`, `commits_to`, `touches`, `interfaces.changes|uses`,
`constraints_read`, `committed_at`), `done_when` (required on a task), `conflicts_with` / `resolution`, `framer_mode`,
`superseded_by`, `mother_jobs`, `prs`, `plan_docs`, and on roots `priority` (`high | medium | low | someday`) and `tags`.
Unknown keys are kept on every write. The body is never touched by the tools except when a tool creates the node.

Ids: a root's id equals its file name; every other id starts with the root's id and a dot
(`apple-watch.pair-through-phone`), is unique across the repository and never changes. A superseded PRD is
`abandoned` with `superseded_by` (there is no `superseded` status).

## Statuses and who sets them

`framing | ready | blocked | in-progress | done | abandoned`.

- **A task's status follows its job.** Enqueue, start, failure, success and PR merge move it with nobody calling
  anything. A failed job leaves the task `blocked` with `blocked_on: ["job:<id>"]`; a retry that starts moves it back to
  `in-progress`.
- **A goal's status follows its children:** all done (or abandoned, at least one done) is `done`; any child in progress
  or done is `in-progress`; any child framing is `framing`; any child ready is `ready`; otherwise `blocked`. Two
  declared exceptions win over the roll-up: a goal `blocked` on `operator`, and a goal `abandoned`.
- **A root with no children** (unframed) keeps the status it was given and is never written by the sync.
  `framing` on such a root means "waiting to be framed", not "being framed".
- **The operator and Ada** set `blocked` on `operator`, `abandoned` and `superseded_by` by hand.

## The gate

A task must pass the trivial gate: a committed approach, a `done_when`, and no more than **`TASK_MAX_FILES = 4`** files
in `approach.touches` (code, its test, and two more, such as a module registration line and a doc). The constant is in
`crates/lambert-core/src/gate.rs` and `lambert.get` reports the gate result in its `gate` block. Whether one session can
do the task is judgment and stays with the framer; a node that cannot pass decomposes into children instead.

## Conflicts

`lambert.conflicts` on a goal lists collisions among its children, rebuilt on every call:

- `file`: two siblings' `touches` share a file.
- `interface`: one sibling `changes` a name another `uses` (for goals, one level deeper, with the pair in `via`).
- `semantic`: approaches that cannot both be true; only the framer judges it, and it is recorded on both nodes.

A child with an unresolved conflict is never `ready`. `lambert.resolve` resolves one by `reorder` (one runs first),
`merge` (one new node; the originals become `abandoned`), `resolution_node` (a new sibling settles shared ground) or
`accept` (file conflicts only, with a `reason`).

## Derived links

A Mother job is linked to a node without anyone writing it down, by (strongest first): `front_matter` (explicit
`mother_jobs` / `prs`), `job_description` (the plan copy has a `Node: <id>` line in its first 40 lines), `plan_doc`
(the plan copy matches a file in the node's `plan_docs`: enqueue ledger path, then SHA-256, then unique first heading),
and `mother_job` (a linked job's PR). A link found several ways appears once with its strongest `linked_via`. **Put
`Node: <node_id>` in a plan's description so its job links itself.** Derived links are never written to files.

## Write-back and drift

At every call that reads the tree (and on the 60 s sync below) each node's status is computed and compared with the last
status computed for it (`derived-status.json`). If it **changed**, it is written to the file (conflict-safe; on a
`write_conflict` it retries at the next call). If it did not change but the file differs, that is a declaration or a
hand edit: the file is left alone and the node carries `status_drift` in `attention`.

## This Mac only

Only the primary `nostromd` serves the tree, and only where `<root>` has `docs/prds` or `.claude/prds`. Anywhere else
every tool, and the CLI, answers `not_on_this_host` (`requires nostromd` outside the daemon; `the plan tree lives on
<primary host>` on a satellite). Sessions a network peer is steering are offered no `lambert.*` tool.

## Workers are read-only

A Mother job's own session may read the tree and never write it. The daemon decides by process ancestry (a
`mother-run-job` process above the caller) and fails closed: an unknown pid or an unreadable process table refuses too
(`not_permitted`). This covers `node_create`, `node_update`, `node_link`, `node_unlink`, `resolve`, `frame`, and
`backfill` with `apply` or `undo`.

## State under `~/.nostromo/lambert/`

`history.jsonl` (tool writes), `pr-states.json` (cached PR states), `job-plan-sources.jsonl`, `derived-status.json`,
`runs/<run_id>.json`, `events/`, `summaries/` and `backfills/<id>/`. None of these is a record for anything a node file says; deleting them loses
caches and history, never plan content.

## Configuration

`[lambert]` in `~/.config/nostromo/config.toml`, every key optional:

| Key | Meaning | Default |
|---|---|---|
| `root` | The repo whose `.claude/lambert/` holds the tree (`~` expanded) | `<code_root>/nostromo` |
| `framer_model` | Model the framer runs on | the crate's (`opus`) |
| `framer_step_budget_usd` | Budget for one framer step | the crate's |
| `framer_run_budget_usd` | Budget for one whole framer run | the crate's |
| `framer_parallel_steps` | Framer steps in parallel | the crate's |
| `framer_context_threshold_tokens` | Context size past which the framer starts a fresh session | the crate's |

## Background sync and PR refresh

When the host is available, the daemon:

- warms the plan-copy fingerprints once at start, so the first call is not slow;
- every **60 s** reads the tree, so statuses follow jobs and are written back with no tool called;
- refreshes the state of open pull requests from GitHub **30 s after start and every 10 minutes** (merged and closed
  states are cached for good); `lambert.get` also refreshes its own subtree within 5 s. `lambert.list` never waits on the
  network;
- marks run records left `running` by a previous daemon process `failed` (`daemon_restarted`).

## The CLI, for scripts

```
nostromo lambert list [--json] [--status S]... [--grain G] [--tag T] [--priority P]...
                      [--blocked-on-operator] [--include-closed] [--depth N|all] [--flat]
```

It is a client of the daemon's `lambert.list` tool on the daemon MCP socket (`~/.nostromo/mcp-daemon.sock`, or
`NOSTROMO_MCP_SOCKET`); each flag maps to the argument of the same name and the CLI holds no Lambert logic. It exists
because Teri's briefing is a bash script that cannot call MCP.

- `--json` prints the tool's answer (`{ as_of, nodes, unregistered }`). Without it, one line per row:
  `node_id  status  progress  attention` (progress `done/total` or `-`; attention reasons comma-separated or `-`;
  children, with `--depth`, indented two spaces).
- **Exit contract.** Exit 0 with the board on stdout. Otherwise **exit 3, nothing on stdout and one line on stderr**:
  the daemon is not running, did not answer within 3 s, or answered with an error such as `not_on_this_host`.

## Backfill

`lambert.backfill` turns existing PRDs that have no front matter into nodes.

1. **Propose** (`{}`): read-only. Lists a proposal per front-matter-less PRD (status, dates, linked jobs, with the
   evidence for each value) and `skipped` files. Before proposing, the daemon refreshes, within 30 seconds, the pull
   request states of the jobs that reach proposals; on a failure or timeout it proposes from the cache. Worker
   sessions may propose.
2. **Review.** Read the proposals. Correct any value with `overrides` (`{ "<node_id>": { "<field>": value } }`) and
   pass `open_phrases` (extra phrases that mark a PRD as still open) when the inference reads a PRD wrongly.
3. **Apply** (`{ apply: true, overrides?, open_phrases? }`): writes the front matter and returns a `backfill_id`.
   Refused for Mother workers.
4. **Undo** (`{ undo: "<backfill_id>" }`): restores the exact prior bytes of every file the apply touched. Refused for
   Mother workers.

The undo data is written before the first file changes, under `~/.nostromo/lambert/backfills/<id>/`. Never run apply
on real files without the L13 procedure.

## The framer

`lambert.frame { node_id, depth? }` turns a node into a tree of goals and tasks. It returns `{ run_id, state: "running" }` at
once and the run goes on in the daemon. By default a run **proposes and writes nothing**; `lambert.frame { node_id,
apply: "<run_id>" }` then writes exactly that proposal (`apply_immediately: true` starts a run that applies its own proposal when it ends). When the run ends,
the session that started it gets one notice (`lambert-frame:<session>#<run_id>`) saying the state and how many
questions it left; read the result with `lambert.get { node_id, include_context: true }`. `frame` is a write, so a
Mother worker is refused (`not_permitted`) and no run record is made.

Every framer step is one headless `claude -p` call that runs in the lambert root. It sees the prompt Lambert gives it
and may use **Read, Grep and Glob only**: no MCP servers (`--strict-mcp-config`), no Bash, no network, no write tool.
`NOSTROMO_LAMBERT_FRAMER=1` is set in its environment so Nostromo's own hooks can tell it from a person's session.
Nostromo holds no framer rule: the prompts, the loop, the caps and the proposal are `lambert-core`'s.

Caps, from `[lambert]` (see Configuration): `framer_model`, `framer_step_budget_usd` (one step; the default is $2),
`framer_run_budget_usd` (the whole run; $25), `framer_parallel_steps` (3) and `framer_context_threshold_tokens`
(80,000: past it the framer starts a fresh session with a lineage summary). A run that passes its budget ends `failed`
with `budget_exhausted`. Expect **$10 to $25** for a mid-sized PRD at the default caps.

Run records are `~/.nostromo/lambert/runs/<run_id>.json` (state, proposal, cost, questions); the event log the framer
writes, and the lineage summaries, are under `~/.nostromo/lambert/events/` and `summaries/`.

`lambert.summarize_lineage { node_id, through_event? }` compresses a node's lineage events into one summary (a CLI call
with the step budget) and appends a `LineageSummaryCreated` event. Asking again for the same range returns the stored
summary and starts nothing. Its errors are `not_found`, `no_lineage`, `store_unavailable`, `budget_exhausted` and
`summarize_failed`.

**No `claude` CLI.** When the daemon cannot find the CLI it logs one warning at start and carries on. `lambert.frame`
(after its availability and worker checks) and `lambert.summarize_lineage` then answer `not_supported`; every other
tool is unaffected.
