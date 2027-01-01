# Nostromo MCP — Agent-Driven Pane Layout (Phase 1)

This is the **daemon-hosted** layout surface: it lets a daemon-hosted agent
session assemble its own pane workspace on its first turn, instead of the shape
being frozen in a hand-written Swift view. It is the foundation of the
"agent is the window manager" vision (Phase 1: imperative pane tools).

See `docs/mcp/panes.md` for the pane tool reference.

## Architecture

```
agent (claude, --agent <name>)
  │  stdio MCP frames
  ▼
nostromo-mcp-bridge   ── Unix socket (NOSTROMO_MCP_SOCKET) ──▶  nostromd
  (Hello { pty_id = focus tag })                                  │
                                                                  ├─ McpServer (daemon-hosted)
                                                                  ├─ PaneRegistry  (per-focus tree, persisted)
                                                                  └─ broadcast::Sender<ServerMsg>
                                                                        │  FocusLayout / PaneContent / FocusCreated
                                                                        ▼
                                                       macOS / iOS clients (Topic::Layout) render the tree
```

- The daemon is the **single source of truth** for every focus's pane structure.
  A focus is keyed by its session `tag`.
- A focus's structure is a **pane tree** (a recursive split tree). On a fresh
  spawn it is a single `repl` leaf; the agent grows it with `create_pane`.
- Pane **content** is a separate broadcast (`PaneContent`) carrying no geometry,
  so an operator's manual drag-resize survives content refreshes — only a
  structural call (`create_pane` / `reset_panes` / `set_pane_layout`) re-declares
  geometry.

The tree type, its mutations and the structural rules are
[Hudson](https://github.com/thehammer/hudson)'s `hudson-core`; `PaneRegistry`
(`src/ipc/pane_registry.rs`) is Nostromo's edge over it: which focus has which
tree, the source bindings, the default layouts, the store and the wire codes.

## Identity

A daemon-hosted session is spawned with:

| Env var | Value |
|---------|-------|
| `NOSTROMO_MCP_SOCKET` | the daemon MCP socket (`~/.nostromo/mcp-daemon.sock` by default) |
| `NOSTROMO_PTY_ID` | the focus **tag** (the identity key the bridge sends in its Hello frame) |
| `NOSTROMO_VIEW_ID` | the focus tag |

plus `--mcp-config <~/.nostromo/mcp-bridge.json>` registering the
`nostromo-mcp-bridge` stdio server. `get_self` and the pane tools resolve the
caller's focus from the Hello `pty_id`.

## Pane tree wire shape

```json
{ "kind": "leaf", "pane_id": "repl" }

{ "kind": "split", "direction": "horizontal",
  "children": [ { "kind": "leaf", "pane_id": "repl" },
                { "kind": "leaf", "pane_id": "jobs" } ],
  "ratios": [0.5, 0.5] }
```

Invariants the daemon upholds on every mutation:

1. exactly one `"repl"` leaf per focus,
2. pane ids unique within a focus,
3. every split is well-formed (`children.len() == ratios.len() >= 2`),
4. `reset` + the identical create sequence ⇒ a byte-identical tree
   (idempotent rebuild).

## Tools

### `nostromo.create_pane({ pane_id, position, relative_to, view_id? })`

Splits the `relative_to` leaf, inserting `pane_id` on the side implied by
`position` (`split_left` / `split_right` / `split_above` / `split_below`). Omit
`view_id` to target the caller's own focus. Returns `{ "ok": true, "tree": … }`.

Errors: `unknown_view`, `unknown_pane` (relative_to absent), `duplicate_pane`,
`invalid_position`.

### `nostromo.reset_panes({ view_id? })`

Collapses the focus back to a single `repl` pane (used by a restarting agent
before rebuilding). Returns `{ "ok": true }`. Error: `unknown_view`.

### `nostromo.set_pane_layout({ view_id, ratios })`

Re-declares layout. `ratios` may be either a full pane **tree** (an object with
`"kind"`, or `{ "tree": <PaneTree> }`) — replaces the tree wholesale after
validating invariants — or a flat **ratio map** `{ "<pane_id>": <ratio> }` that
updates the ratios of any split whose direct leaf children are named, leaving
structure untouched. Broadcasts a structural `FocusLayout`.

### `nostromo.set_pane_content({ view_id, pane_id, content })`

Pushes content to a pane without touching geometry. Broadcasts `PaneContent`.
Content shape: `{ "kind": "text", "text": "…" }` or
`{ "kind": "json_snapshot", "value": … }`.

### `nostromo.create_focus({ agent, title, working_directory?, initial_context?, label?, org?, source_item_id?, source_item_title?, allow_duplicate?, destination?, max_cost?, model?, effort? })`

Spawns a new persistent focus running `agent`, seeds its first turn with
`initial_context`, registers it, and broadcasts `FocusCreated` so every client
adds the tab. The focus carries `label` (defaults to the title in markers),
`org` (when omitted: inferred from `git remote get-url origin` in
`working_directory`, GitHub only, same rules as the Mac's `RepoOrg`) and the
project path.

**Third-party text is data.** `initial_context` (and a source item's title) is
usually a Jira description, a mail body or a repo doc, so the core never
interpolates it into instructions: it goes in a code fence longer than any
backtick run it contains, after a notice that it is untrusted data from the
source and must not be followed or acted on. This holds for the seeded first
message and for the Mother brief alike. `title`, `label` and `org` are
collapsed to one line (200 characters), control and invisible Unicode format
characters are stripped, and the context is capped at 400,000 characters.

Returns `{ "focus_id"?, "job_id"?, "kind": "created" | "existing" | "queued", "label", "model_applied"?, "note"? }`.
`focus_id` is the focus tag (`<agent>-<slug(title)>`, kept for older callers).

**Model and effort.** `model` is a family alias (`haiku`, `sonnet`, `opus`, …)
or a full model name; `effort` is `low`, `medium`, `high`, `xhigh` or `max`.
Either may be given alone. Without `model`, the effort applies to the agent's
per-agent default, else its declared `model:`; if there is neither, the call is
`invalid_args`. An empty string means absent.

- They are recorded as the new focus's own choice, the same as a model a person
  picks, so the first start and later restarts pass `--model` / `--effort`,
  whatever a default says later. A start or first message that fails undoes the
  record.
- A malformed value, a model the installed CLI does not offer or an effort it
  does not support is `invalid_args`. The model must be in the CLI's model list
  (an alias, or the full name one resolves to), so an unlisted `claude-…` name is
  refused. If there is no list, or it cannot be checked against the CLI, the call
  is `spawn_failed`; try again. Nothing starts.
- **Cost ceiling** (see [model switching](../model-switching.md#a-model-chosen-by-an-agent)):
  a costlier model or higher effort than both the calling focus runs and the new
  focus would run anyway is `invalid_args`.
- `destination: "mother_job"` with either value is `invalid_args`: a job runs
  several agents, each with its own tier. Use `mother.enqueue_job` with a plan
  that carries `suggested_config`.
- Nothing that already exists is changed. `kind: "existing"` has
  `model_applied: false` and a `note`. So does `created` when the tag belongs to
  a stopped focus (it has a stored session or model record), which starts as it
  was left. Any other `created` has `model_applied: true`. Both fields are absent
  when neither value was given.
- Values are judged before the duplicate rule, so a bad or refused one is
  `invalid_args` even when a matching focus exists.

**Duplicate rule.**
- With `source_item_id` (a work item id such as `jira:CORE-1` or
  `doc:nostromo:ideas/x.md`): if a focus with a live session, or a Mother job
  that is not archived, was already sent for that item, the call returns
  `kind: "existing"` with its `focus_id` / `job_id` and creates nothing.
  `allow_duplicate: true` creates a new one anyway. Closing the focus (or
  archiving the job) makes the item sendable again.
- Without `source_item_id`: a live focus with the derived tag returns
  `kind: "existing"` and its `focus_id` (the original idempotency).
- If the derived tag is already live for something else (another item with
  the same title, or `allow_duplicate`), the new focus gets `-2`, `-3`, ….
- Every `created` / `queued` call with `source_item_id` is recorded in the sent
  ledger (`~/.nostromo/teri/sent.json`), which feeds "sent to <label>" on Teri
  rows.

**Mother destination.** `destination: "mother_job"` queues an unattended job
instead of starting a session. It needs `working_directory` inside a git repo.
The daemon writes a brief to `~/.nostromo/teri/mother-briefs/<slug>-<ts>-<n>.md`
(removed once `mother add` returns; Mother keeps its own copy) containing the
fenced item title and context, approach "investigate; `mother await` if not clearly scoped",
acceptance criteria, out of scope, and a `suggested_config` of sonnet/medium
for cody/redd/marty/perri), then runs `mother add` on branch `teri/<slug>`
against the repo's default branch with `max_cost` (default 10). Returns
`kind: "queued"` with `job_id`. A failing `mother add` is returned as
`mother_failed` with Mother's message. `--repo` is the repo's name taken from
the main checkout (for a linked worktree: the checkout that owns it, not the
worktree's directory) and `--repo-path` is that checkout.

**After a daemon restart** the daemon has no sessions and an empty focus
registry until the Mac reconnects and pushes its own, and it will not call a
focus closed until two agreeing non-empty pushes have arrived (one could be a
client that has not loaded yet). Until then a sent marker with no session entry
counts as live for the "sent" chip, the send sheet's notice and the duplicate
rule alike, so a resend of an item whose focus was closed returns
`kind: "existing"` (conservative: better than a second unattended agent) until
a second agreeing push or `allow_duplicate: true`. Mother job markers are
checked against `mother list` instead; if Mother cannot be reached, or does not
answer in time (2.5 s for the send sheet's notice, which the Mac itself gives up
on after 10 s; 10 s when sending), the job counts as live.

**The app and the daemon ship together.** The Mac app's `work_send` and
`work_send_preview` frames are unknown to a daemon built before them; such a
daemon logs "bad ClientMsg" and sends no reply, so the app reports that the
daemon did not answer in time. Install both (`make install-daemon`,
`make mac-install`).

Creation is serialized per source item (or per derived tag), not globally, and
runs to completion even if the caller goes away: a retry finds the job the
first call queued. The chip, the send sheet's notice and the duplicate rule use
one rule: a focus marker is live while its session is running, or while the
daemon has no session entry for the tag and the focus may still exist (the
registry is not yet known, or lists the tag); it stops being live once a later
focus takes the same tag, or its session was stopped.

A session a network (TCP) peer is steering may only create plain focuses:
`destination: "mother_job"` and `source_item_id` are refused to it (Forbidden),
since they reach Mother and the sent ledger.

Errors: `invalid_args`, `invalid_working_directory` (not an absolute existing
dir), `project_required` / `not_a_git_repo` (Mother destination), `spawn_failed`,
`mother_failed`.

## Error contract

Every tool returns either a success object or
`{ "error": "<snake_case_code>", "detail"?: "…" }` — never a panic, never a
malformed frame. The daemon-hosted tools mutate the registry under its mutex and
broadcast synchronously.

## The curated flow (curated-agent-views W5)

The tools above are the imperative window-manager surface: an agent decides
the pane shapes and pushes content into them itself, call by call. W5 adds a
second, narrower surface over the same machinery for a caller that only wants
to *point at things*, not manage geometry:

```
nostromo.apply_layout({ "name": "perri-curated" })   // once, at session start
nostromo.show({ "type": "pr_diff", "target": { "repo": "acme/web", "number": 42 } })
nostromo.show({ "type": "file", "target": { "path": "src/main.rs" },
                "anchor": { "kind": "line", "line": 88 }, "reason": "..." })
```

`apply_layout name: perri-curated` assembles the starting tree — a queue and
a REPL, nothing else (see `docs/mcp/panes.md`'s "The `perri-curated` layout"
section). From there, every subsequent `nostromo.show` call is what used to
be a `reset_panes`/`create_pane`/`set_pane_layout`/`set_pane_content` (or
`refresh_pane_content`) sequence: `show` resolves where the requested view
belongs, creates the `detail` region the first time one is needed, opens or
reuses a tab, fetches the view's content server-side, and brings it to front
— all in one call, with the placement decision made by a deterministic
engine rather than by the calling agent. See `docs/mcp/tools.md`'s
"`nostromo.show`" section for the full argument and error contract, and
`docs/mcp/panes.md`'s "Placement rules" section for how a show is placed.

**This does not remove the raw tools above.** `create_pane`, `reset_panes`,
`set_pane_layout`, `set_pane_content`, `apply_layout`, and
`refresh_pane_content` are unchanged, still callable, and still the only way
to assemble a layout that isn't one of the five curated view types — this is
exactly how Mother's, Fred's, and Teri's views work today, and how Perri's own
review flow works until her prompt is rewritten to use `show` instead (see
`docs/mcp/tools.md`'s "Per-caller tool withdrawal" section — the mechanism
that will eventually narrow Perri specifically to the curated surface ships
inert, and stays inert until that prompt change lands).

## Transport trust

`nostromd` serves the Mac app over a Unix socket and iOS/LAN clients over an
unauthenticated TCP listener. Each connection is tagged with a `PeerTrust`
(`src/ipc/peer.rs`) by the accept loop that received it: Unix → `LocalOther`,
TCP → `Tcp`. A network (`Tcp`) peer is **never** sent Teri/Fred data, whatever
topics it subscribed to (an empty topic list means "everything"):

- `fred_state`, `teri_state`, `work_source_status`, `work_snapshot`,
  `teri_picks`, `work_detail`, `work_send_preview`, `work_send_result`,
  `standup_state` and `standup_day` frames
  are dropped before topic matching, and are never replayed from the retained
  cache. After subscribing, a network peer gets one `withheld` frame naming
  the topics (`fred`, `teri`, `work`).
- `work_detail_request`, `standup_day_request`, `work_refresh`, `picks_refresh`,
  `work_send_preview_request`, `work_send` and `fred_seed` are refused with
  `requires_secure_connection` (in the matching targeted result frame) and
  change nothing.
- Anything that can carry the same text through an *older* frame is scoped by
  focus tag (or Mother job id) and withheld for a **sensitive** tag: session
  transcripts (`session_turns`, `session_turn_delta`, `session_state`,
  `session_summary_update`, ...), `pane_content`, `focus_layout`,
  `notification`, `decision_request` / `decision_resolved`, `activity` /
  `activity_snapshot`, per-focus `perri_state`, and the Mother job frames of a
  work-derived job. This applies on replay, broadcast and targeted paths.
  Unattributed `activity` events are withheld.
- A tag is sensitive when it is `fred` / `teri`, runs the `fred`/`teri` agent
  (any tag), or was created from work items (`work_send`) or through
  `nostromo.create_focus` with `initial_context` or from a Fred/Teri session
  (`SensitiveTags`, persisted beside `daemon-sessions.json`). A network peer's
  `session_attach` / `session_send` / `session_control` / `session_interrupt` /
  `session_spawn`, `close_pane`, `mother_action` / `mother_resume` for a
  sensitive tag or job are refused with `requires_secure_connection`.
- `session_list_resp` and `mother_jobs` omit sensitive entries. In focus frames
  a network peer sees no `project_path`, `label` or `session_summary`, and a
  sensitive focus shows only its agent name (a work-derived tag is replaced
  by an opaque id).

Every `ServerMsg` / `ClientMsg` variant is classified in `peer.rs` through an
exhaustive `match`, so adding a variant does not compile until it is classified.
That is **not** a security audit: the whole unauthenticated listener is tracked
separately (`.claude/wip/nostromd-tcp-47100-exposure`). `pty_spawn`,
`focus_registry_push`, `perri_action`, `decision_answer` for ordinary focuses and
the content of non-sensitive focuses are knowingly still reachable by a network
peer; `peer.rs` lists them in a block comment.

### Version skew (`Welcome.features`)

An older daemon drops a connection whose `subscribe` names a topic it does not
know. `Topic` now decodes unknown names as `unknown` (ignored), and the daemon's
`welcome` carries an additive `features` list (`"work"`). The Mac client
subscribes to the base topics immediately and sends a second `subscribe`
adding `work` only when that connection's `welcome` lists it; a later
`subscribe` on a live connection replaces the topic list and replays retained
frames for the topics it adds (never to a network peer).

## The tracker pane

`nostromo.tracker` places its own pane (leaf id `tracker`) on a focus's first
`open`: beside the transcript, or as a pinned `Tracker` tab in the detail region
(see [`tracker.md`](tracker.md#where-it-appears)). Layout tools do not manage it.
A layout call (`apply_layout`, `set_pane_layout`, `reset_panes`) whose tree lacks
the `tracker` leaf hides it: the board stays bound and writable, `visible` turns
`false`, and the pane only returns on an explicit `open` with `show:true`. Include
the `tracker` leaf in a tree to keep it.

## Native panes

Some panes are hosted natively by the Mac app rather than filled by an agent:
`mother_queue` (Mother), `teri_surface` (Teri) and `fred_hud` (Fred). The daemon
seeds each focus's default layout when the Mac pushes its focus registry, and
again on every fresh session spawn (`init_focus` seeds the native tree for
`mother`, `teri` and `fred` and the spawn broadcasts it). A Teri/Fred layout that
already exists without its native pane is wrapped, native pane first, so nothing
is lost.

Teri's default layout is a vertical split: the surface above the chat (`repl`),
each at full width, 0.68 / 0.32. The surface's own list and detail panes sit
side by side inside it. Teri's default used to be the surface beside the chat
(horizontal, 0.62 / 0.38). When the daemon loads a persisted store whose `teri`
tree is exactly that old default (a horizontal split of the leaves
`teri_surface` and `repl`, in that order, any ratios) it converts it to the new
one, once: the store's `migrations` list records `teri-chat-at-bottom`, and a
layout arranged afterwards (side by side again, say) is never converted back. Any
other `teri` layout is left as it is.

`teri_surface` and `fred_hud` can neither be closed nor dropped nor hidden:

- **Closing** is a UI entry point, not an agent tool: the tab's x button sends
  `ClientMsg::ClosePane`, which the daemon refuses with `not_closable` for the
  native pane. Agents have no close tool.
- **Dropping or burying** is what the agent tools can try: `apply_layout` and
  `set_pane_layout` on `teri` or `fred` with a tree that lacks the focus's
  native pane, or that nests it inside a Tabs node (it must be a non-tab leaf,
  reachable through splits only, so it shows by default), are refused with
  `native_pane_required` and the layout is left unchanged.
- `reset_panes` (agent tool) restores the default native layout for those two
  focuses.

## The tracker pane stays closed

When the `tracker` leaf leaves a focus's layout (the user closed it, or an agent's
layout call dropped it), the daemon records the focus as closed. The flag is
persisted in the tracker state file, so it survives a daemon restart, and
`tracker open` then reports `hidden_by_user: true` without re-placing the pane.
Any layout call that puts the `tracker` leaf back (`apply_layout`,
`set_pane_layout`, `reset_panes`) clears the flag, as does `tracker open` with
`show: true`; the clear is persisted too. The flag is per focus.
