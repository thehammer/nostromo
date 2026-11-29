# Jonesy: session hand-off (2026-11-29)

For a Claude Code session picking this work up on another machine. Everything described here is
merged; nothing is in flight. Read `docs/plans/jonesy-in-nostromo.md` first: it is the plan, and its
"Next" and "Known gaps" sections are current as of this date.

## Picking it up

1. Pull `main` in both repositories (`thehammer/nostromo`, `thehammer/jonesy`). Clone them side by
   side, so `../jonesy` resolves from Nostromo for path dependencies during development.
2. Start the session in the Nostromo checkout and have it read this file and
   `docs/plans/jonesy-in-nostromo.md`.
3. Before new work, deploy `main` and run the host check below: #585 has not run on a host.
4. The cloud session this came from was `session_01CCkSDe6D7kKQ9jAowbmzvH`
   (<https://claude.ai/code/session_01CCkSDe6D7kKQ9jAowbmzvH>). Its conversation is long and has
   been summarised several times; this file and the plan are the better starting point.
   To continue that conversation itself in a terminal: from a clean checkout of this repository,
   signed in to the same claude.ai account, run
   `claude --teleport session_01CCkSDe6D7kKQ9jAowbmzvH` (or `claude --teleport` for a picker).

## Where things stand

| Repository | `main` at | What is there |
|---|---|---|
| `thehammer/jonesy` (public, Apache-2.0) | `32fddba` | `jonesy-core` (delivery engine, claims, hub, lanes, log-shaped subjects, `retract`) and `jonesy-github` (GitHub vocabulary, pull request outcomes). 60 tests. PRs #1 to #5 merged. |
| `thehammer/nostromo` | `3af240f` | The notice engine runs on Jonesy's hub with three lanes. PRs #555, #559, #568, #583, #585 merged. |

Nostromo pins both Jonesy crates by git `rev` in `Cargo.toml` (currently `32fddba68e36…`). A Jonesy
change reaches Nostromo only when those two lines move.

No open PRs besides the one adding this file. No uncommitted work. The cloud session's branch
(`claude/dazzling-edison-re6sm3` in both repositories) holds nothing that is not on `main`.

## What is built

All in `src/mother/notices/` unless noted. The engine's `State` owns one `jonesy_core::Hub`.

| Lane | Subjects | What it carries | Rules |
|---|---|---|---|
| main | `mother://job/<id>` | Job notices; a job's PR opened, merged, closed or needing attention, told as a change of the job | 30 s window, 6 turns an hour, loop guard, notify switches |
| `pr` | `github://owner/repo/pull/N` | A PR a focus opened itself needs attention (`pr_notice.rs`) | Same rules, its own hourly budget, same switches |
| `terminal` | `terminal://<id>` | What terminal follow sends its follower (`terminal_lane.rs`) | No window, no cap, no loop guard, no switches, nothing stored |

Also built:

- The github-relay is a Jonesy source (`src/data/relay_source.rs`). Perri's queue and the
  authored-PR list observe the plane (`NoticeEngine::observe_github`).
- Auto-tell (`src/data/authored_prs/auto_tell.rs`), behind `authored_prs_auto_tell` (default off):
  a job-owned PR goes to `pr_attention`, a linked or on-branch PR to `pr_notice`. A PR untouched
  for 24 hours is left to the click.
- Session side (`src/ipc/session_manager/inject.rs`): three message classes written by the plane,
  keyed `mother-notice:`, `pr-notice:` and `terminal-follow:`. Each combines only with its own kind.
- Terminal follow's daemon sink is `PlaneSink` (`src/terminal/follow/manager.rs`). Follow still
  decides what is sent and when.

## What has and has not run on a host

- Tried on Kobe: job notices through Jonesy, the relay as a source, the authored-PR list as an
  observer, auto-tell for a job's PR (the focus acted on it).
- **Not yet tried on any host:** everything in #585. That is PR notices for a PR a focus opened
  itself, and terminal follow on its lane. Terminal follow changes for every follow as soon as the
  new daemon runs; there is no flag.
- Also unverified on a host: Perri's queue refreshing from the plane.

Suggested check after deploying #585:

1. Follow a terminal. Produce output while the follower's session is idle, then while it is busy,
   then stop the follow. Each should behave as before.
2. With `authored_prs_auto_tell = true`: a PR on a branch a focus is on, with a failing check,
   should produce one turn drawn as `ⓘ PR owner/name#N needs attention`.

## Next

In order, from the plan:

1. **Route what the relay reports into the PR lane.** A focus that owns a PR claims its subject,
   so reviews, new commits and finished checks are told as they happen. Review text is untrusted
   content. A review request wakes Perri.
2. Peer messages between sessions, observed.
3. Significance, expectations and backoff for the terminal.
4. The browser as a second followed surface.

Decision pending, not urgent: CloudEvents. The recommendation given was to adopt it at the edges
(the out-of-process source protocol, and forwarding between hosts) and keep the Rust envelope as it
is, adding an event `id` now. Nothing has been built for it.

## How this work has been done

- **Parity first.** Code is moved, and the existing tests are the check. Behaviour differences are
  written into the plan doc as a table.
- **Jonesy is public.** No Nostromo, Mother, Carefeed, host or person names in it, in code, tests,
  comments or docs. Its `CLAUDE.md` has the rules (pure core, generic vocabulary, stored shapes are
  a contract, tests named as sentences).
- **Local development across the two repositories:** point Nostromo at `../jonesy/crates/...` with
  path dependencies while working, then merge Jonesy, re-pin by `rev`, and only then open the
  Nostromo PR.
- **Merging:** Jonesy PRs as merge commits, Nostromo PRs squashed. The owner gave standing
  permission to merge in both repositories once PR checks are green. They are called "PR checks"
  here, not CI.
- **After a squash merge**, bring the working branch up to date with `git merge origin/main`. Do
  not force-push.
- **One change per push to an open PR.** A push cancels the Mac test shards in progress and the
  "Swift tests (Mac app)" summary job then reports failure for the old commit. That is not a real
  failure. The Mac shards can sit queued for 40 minutes or more.

## Running the tests

Jonesy:

```sh
cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
```

Nostromo, the suites this work touches:

```sh
cargo test --lib -- notices:: authored_prs:: session_manager:: stream_json relay terminal::
cargo clippy --lib --tests -- -D warnings
```

On the cloud container three `session_manager::orphan_tests` failed on unmodified `main` (it runs
as root). Expect them to pass on a laptop; if they fail there, that is new.

## Documents

- `docs/plans/jonesy-in-nostromo.md`: the plan, the terminal lane, next steps, known gaps.
- `docs/plans/jonesy-switch-handoff.md`: the earlier hand-off for switching Kobe onto #555.
- `docs/authored-prs.md`: auto-tell and the PR notice. `docs/terminal.md`: follow. `docs/mother-focus.md`: job notices.
- In Jonesy: `docs/vision.md`, `docs/design.md` (status table and roadmap), `docs/prior-art.md`.
- Two private Claude documents hold the original survey and design, and the longer story of the
  full experience. Their Status section was updated on this date; the repositories are the source
  of truth where they differ.
