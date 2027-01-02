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
`backfill`, `job_plan`, `join_settle`) are live.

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
operator), `approach` (required on a task: `summary`, `commits_to`, `touches`, `interfaces.creates|changes|uses`,
`estimated_lines`, `constraints_read`, `committed_at`; `creates` lists names the task adds, `estimated_lines` the
production lines it expects to change, and both are kept on every write), `done_when` (required on a task), `conflicts_with` / `resolution`, `framer_mode`,
`superseded_by`, `mother_jobs`, `prs`, `plan_docs`, and on roots `priority` (`high | medium | low | someday`) and `tags`.
Unknown keys are kept on every write. The body is never touched by the tools except when a tool creates the node.

Ids: a root's id equals its file name; every other id starts with the root's id and a dot
(`apple-watch.pair-through-phone`), is unique across the repository and never changes. A superseded PRD is
`abandoned` with `superseded_by` (there is no `superseded` status).

## Statuses and who sets them

`framing | ready | blocked | in-progress | done | abandoned`.

- **A task's status follows its job.** Enqueue, start, failure, success and PR merge move it with nobody calling
  anything. It is `done` only when the pull request's work is on the default branch (see below). A failed job leaves the task `blocked` with `blocked_on: ["job:<id>"]`; a retry that starts moves it back to
  `in-progress`.
- **A goal's status follows its children:** all done (or abandoned, at least one done) is `done`; any child in progress
  or done is `in-progress`; any child framing is `framing`; any child ready is `ready`; otherwise `blocked`. Two
  declared exceptions win over the roll-up: a goal `blocked` on `operator`, and a goal `abandoned`.
- **A root with no children** (unframed) keeps the status it was given and is never written by the sync.
  `framing` on such a root means "waiting to be framed", not "being framed".
- **The operator and Ada** set `blocked` on `operator`, `abandoned` and `superseded_by` by hand.

### Done means on the default branch

A merged pull request counts only if its work reached the repository's default branch. One merged into another
feature branch leaves the task `in-progress`, and so its goal not done:

- **merged, not on main** (`merged, not on main (merged into <branch>)`): GitHub says the merge commit is not in the
  default branch. `lambert.get` gives this in `not_done_because`, and the node carries `merged_not_on_main` in
  `attention`. It is asked again hourly, since the branch can reach `main` later. That
  recheck only sees the task's own merge commit: if the feature branch reaches `main` by a **squash or rebase**, the
  commit never does, so link the later pull request by hand (below).
- **not known** (`merged; not known to be on main: <why>`): GitHub has not answered yet (`not checked yet`), the
  comparison failed, or there is no merge commit or default branch to compare. It raises no attention, and a node file
  that already says `done` is not rewritten while the answer is unknown.

If the work reached `main` through a later pull request (the feature branch was merged, say), link that one by hand:
`lambert.node_link { node_id, pr }`. A merged one that is on `main`, and was not merged before the task's own,
completes the task.

### Waiting across goals

A task's `after` may name a task in another goal. "Ready" also respects waiting goals: a task is not ready while a
goal above it waits for something unfinished. `lambert.get` says what holds a task (`held_by`), and which unfinished
work a task was started ahead of (`ahead_of`).

## The gate

A task must pass the trivial gate: a committed approach, a `done_when`, no more than **8 production files** in
`approach.touches` (test files are not counted) and no more than **200 estimated production lines** in
`approach.estimated_lines` (0 means not estimated and is not checked). The constants are in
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

## Joins

A **join** is a place where one task relies on another: two tasks make the same thing, or a node says another one
supplies or connects something and no task of that node does. `lambert.joins { node_id: "<goal>" }` reads the whole
plan under a goal and lists the joins nobody has settled, the files many unfinished tasks touch, the warnings about
pull requests (below) and what finished jobs left for another task. Only the unstarted tasks on an open join are held.

Answer one with `lambert.join_settle { node_id, join: "<key>", answer, ... }`; each listed join comes with the call to
make.

| The item | `answer` |
|---|---|
| a join | `owner` (needs `owner`), `first` (needs `first`), `separate` (needs `reason`) |
| names in two languages that are one thing | `same_thing` (needs `names` and `tasks`) |
| a busy file | `order`, or `side_by_side` (needs `reason`) |
| a pull request warning | `separate`, or for a name that never appeared `dropped` (both need `reason`) |
| something left for another task (a `left:` key) | `assign` (needs `task`), or `closed` (needs `reason`) |

Which joins there are, what holds a task and what reopens an answer are `lambert-core`'s rules; its README describes
them.

## Warnings about pull requests

Tasks also add things they never declared, so the names each linked pull request **adds** are compared with the plan
and with the other pull requests of the same plan. A warning never changes a status, holds a task or delays a merge.
Each linked pull request is in one of three states:

- **clean**: its changed files were read in full at its current commit, compared, and nothing is open.
- **warnings**: something is open about it, either a warning or an open join on its task.
- **not checked**: no answer can be given, with why. There is no GitHub token; a request failed, timed out or hit the
  rate limit; the repository or pull request was not found; it has more than 1,000 changed files, or not all of them
  were listed; a patch did not show enough to read it in full; a new commit has not been read yet; or there is no
  readable plan to compare it with. **Not checked is never shown as clean.**

"Clean" compares with the other pull requests **read so far**. One opened in the last few minutes, or one whose read
keeps failing, can still add the same name; the warning appears once it has been read.

## Left for another task

A job can finish with something missing that another task must do. A job plan written by `lambert.job_plan` asks the
pull request body to say so in one fenced block:

````markdown
```left-for-another-task
[
  {
    "missing": "The Retry button has no action yet",
    "name": "Panel.onRetry",
    "task": "widgets.panel.retry-action",
    "until_then": "The button shows but does nothing"
  }
]
```
````

`missing` and `until_then` are required, `name` and `task` are not, and `[]` means nothing was left. At most 20 entries
and 16 KB are read. A job was asked for the block when its plan has the line
`<!-- lambert:left-for-another-task v1 -->`. An open entry keeps the goal above it from `done`, and so does a missing or
unreadable block from a job that was asked; `lambert.joins` lists them and `lambert.join_settle` answers them. The body
of a public pull request says this in public.

## What is read from pull requests

30 s after start, and then every 10 minutes, after the PR states, the daemon reads the pull requests the plan wants
checked: the pull request itself (its head commit and body) and, when the head is one it has not read, its list of
changed files. An open one is read again on every run; a merged one once more after the merge, then never. One run reads
at most 30, open ones first and the longest waiting before the rest, for at most 60 s. It stops at the rate limit, on a
timeout, or at the second failure in a row to reach GitHub (no connection, a server error, a refused token); a failure
that is one pull request's own (not found, no access, a reply that makes no sense) does not stop it. The list in a body
is kept whenever the pull request itself was read, even if its changed files could not be. `lambert.list`, `lambert.get` and `lambert.joins` answer from memory and never make these
requests.

`pr-contents.json` keeps, for each pull request:

- the head commit, when it was read and whether it was merged then;
- the **names** it adds: types, functions, setting keys, paths of new files, and Swift UI strings (three words or more)
  **in full**;
- **every identifier-like word on every added line** of the files read, comments, strings and prose included (test, lock
  and generated files are skipped; at most 20,000 different ones). A secret or a person's name typed on an added line can be among
  them;
- the **entries** of its left-for-another-task block, with their text as written (or that there is no block, or that it
  cannot be read);
- why a read failed or was only partial, which can name a file;

and which sessions were told of which warning. **No patch, whole body or whole source line is stored** (a UI string or a
block entry can be all the words of its line), and none of this is logged. The file is readable by its owner only (mode
0600). If it is missing, or cannot be read, the daemon starts with an empty one: every pull request is not checked until
it is read again, and open warnings may be said once more.

### Telling the session

A new warning about an **open** pull request is said to the session that queued its job (the origin the daemon vouches
for, never one the job claims), once for each warning and session, in one message for all that are new:

```text
<nostromo-lambert-joins count="1"/>
PR #12: <what lambert-core says of the warning> Read it with lambert.joins { node_id: "<goal>" }
Each is a warning about where pieces of the plan meet; it does not block.
```

A delivery that fails is tried again on later runs for 24 hours. A job queued with notices off gets none, and a warning
whose pull requests are all merged is not said.

### In the ready notice

The "ready to merge" notice of a pull request that is linked to a plan ends with `; joins: not checked`,
`; joins: clean`, or `; joins: 1 warning` / `; joins: 3 warnings` (warnings and open joins together), for the commit the
notice names. It says nothing for a pull request outside any plan, or where the tree is not served. The notice does not
wait for a read, so one sent soon after a push often says "not checked".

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
(`not_permitted`). This covers `node_create`, `node_update`, `node_link`, `node_unlink`, `resolve`, `frame`, `job_plan`,
`join_settle`, and `backfill` with `apply` or `undo`.

## State under `~/.nostromo/lambert/`

`history.jsonl` (tool writes), `pr-states.json` (cached PR states), `pr-contents.json` (names, added words and left-over lists read from
pull requests), `job-plan-sources.jsonl`, `derived-status.json`,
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
| `job_plan_repo` | Repository named in a job plan | the folder name of `root` |
| `job_plan_base_branch` | Base branch named in a job plan | `main` |
| `job_plan_branch_prefix` | Put before a plan's suggested branch name | the crate's (`feat/`) |
| `job_plan_plans_dir` | Where plans are written, relative to `root` | the crate's (`.claude/plans`) |
| `job_plan_rules` | Standing rules, a list, one bullet each in every plan | none |
| `job_plan_suggested_config` | The `suggested_config:` YAML copied into every plan | `cody`, `redd`, `marty` and `perri` at `sonnet`, `medium` |

## Job plans

`lambert.job_plan { node_id, repo?, base?, overwrite? }` writes the plan file for a **ready** task (brief, binding
decisions, files, acceptance criteria, what other tasks own) and links it to the node; it does not enqueue a job.
Enqueue the file it returns. Its `Node:` line links the job back to the task. A plan edited by hand is not replaced
unless `overwrite` is set.

## Background sync and PR refresh

When the host is available, the daemon:

- warms the plan-copy fingerprints once at start, so the first call is not slow;
- every **60 s** reads the tree, so statuses follow jobs and are written back with no tool called;
- refreshes pull-request states from GitHub **30 s after start and every 10 minutes**, at most 50 a run. Open ones go
  stale after 10 minutes and closed ones are kept for good. A merged one also records whether its work is on the default
  branch: **yes** is kept for good, **no** is asked again after an hour, **not known** after 10 minutes. Merged entries
  cached before this was recorded are checked once, and while any remain a run carries on in batches of 50, up to 500,
  stopping at the first rate limit or failed request. Within each kind (open or new, unchecked, due a recheck) the one
  fetched longest ago goes first, never fetched before all. `lambert.get` also refreshes its own subtree within 5 s.
  `lambert.list` never waits on the network;
- then reads what linked pull requests hold (see "What is read from pull requests");
- marks run records left `running` by a previous daemon process `failed` (`daemon_restarted`).

### A damaged PR-state cache

If `pr-states.json` cannot be read, an empty cache would let `done` files be rewritten. Instead the daemon renames it to
`pr-states.json.bad-<time>`, writes the marker `pr-states.rebuilding` and logs a warning. Until every linked PR has been
fetched again (up to 500 a run, across restarts), no node file is written: every `lambert.*` tool and the CLI answer
`pr_states_not_available` (`PR states not available yet`), and the status sync waits. With no GitHub token it stays that
way; fix the token. Do not delete the marker to skip the wait.

A rebuilt cache only knows what GitHub says now. A merged PR that GitHub no longer shows (deleted repo, access lost)
comes back unknown, so a `done` task resting on it can be rewritten to `in-progress`; the `.bad-` file holds the old
answers.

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
