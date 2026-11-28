# Hand-off: switching a host's notice engine onto Jonesy

**Written:** 2026-11-28, by the session that built it (a cloud container, not a Mac).
**For:** a Nostromo session on the host being switched (first: Kobe), and the operator.
**Status:** both PRs open and green in CI. Nothing is merged or installed yet.

## What this is

Mother job notices (the message a focus gets when a job it queued moves) used to be one engine in
`src/mother/notices/`. They now run on Jonesy (<https://github.com/thehammer/jonesy>, public,
Apache-2.0), an event plane this engine is the first piece of:

- **Sources** say what happened: the job feed (`src/mother/notices/source.rs`) and Jonesy's GitHub
  source (PR merged or closed).
- **Claims** say who hears it: the focus that queued a job claims the job, and its PR about the job.
- **The hub** (`jonesy-core`) routes each event to the focuses that claimed it and decides when they
  are told: batch windows, switches, holds, the hourly cap, the loop guard.

`state.rs` is the edge between Jonesy's names and Nostromo's. Background: `docs/mother-focus.md`,
"Job notices".

## Where things stand

| | PR | CI | Notes |
|---|---|---|---|
| Jonesy | thehammer/jonesy#1 | green | 36 tests |
| Nostromo | thehammer/nostromo#555 (draft) | green, all 14 checks | 148 existing notice tests unchanged, 2 added |

The Nostromo PR pins `jonesy-core` and `jonesy-github` by git revision to the **head of the Jonesy
PR's branch**, not to Jonesy's `main`.

## Step 1: land the two PRs (operator, or a session the operator asks)

1. Merge thehammer/jonesy#1.
2. In Nostromo's `Cargo.toml`, set `rev` on both `jonesy-core` and `jonesy-github` to the commit now
   on Jonesy's `main`. Run `cargo check --lib` so `Cargo.lock` follows, and push to the PR branch
   (`claude/dazzling-edison-re6sm3`).
3. Wait for CI, mark thehammer/nostromo#555 ready, merge it.

Why the order: if the Jonesy PR is squash-merged, the pinned branch commit ends up on no branch and
can be garbage-collected, and the Nostromo build would then fail to fetch it.

## Step 2: install on the host

**The session cannot do this step itself.** Restarting `nostromd` ends every agent session the
daemon hosts, including the one reading this. `make install-daemon` runs `bin/nostromo-restart-guard`
for that reason. The session prepares and checks; the operator runs the install from a plain
terminal.

Session, before the install:

1. Confirm the checkout is on `main` at or after the merge of #555, and that
   `grep -n jonesy Cargo.toml` shows both crates pinned to a commit on Jonesy's `main`.
2. Confirm the host can fetch the dependency: `cargo fetch` (it clones
   `https://github.com/thehammer/jonesy`; the repository is public). If the host's network policy
   blocks it, stop and tell the operator.
3. Build without installing: `make daemon`. Report any failure verbatim.
4. Back up the notice store: copy `~/.nostromo/mother-notices.json` to
   `~/.nostromo/mother-notices.json.pre-jonesy`. This is the rollback file (see "Rollback").
5. Note what is in flight: any Mother job in `awaiting`, and any focus with held notices (the Mother
   pane shows both). Tell the operator, so a notice that arrives during the restart is not a
   surprise.

Operator, in a terminal outside Nostromo:

```sh
make install-daemon
```

## Step 3: verify (a fresh session, after the restart)

No behaviour should differ except the one change below. Check, and report each as pass, fail or not
checked:

1. The daemon is up and the log has no errors mentioning notices:
   `tail -n 200 ~/.cache/nostromd/log/nostromd.log*`.
2. Nothing was re-announced at startup: no focus got a notice for a job that had already been told
   before the restart.
3. Settings survived: each focus's notify switch and the global switch are what they were.
4. A new notice works end to end: queue a small Mother job from a focus (or wait for a real one) and
   confirm the focus gets one `<nostromo-mother-job …/>` message when it succeeds, about 30 seconds
   after the change, and that the job's notice record says `told`.
5. A PR outcome works: when a job's PR merges, its focus gets one `pr_merged` notice, once.
6. `~/.nostromo/mother-notices.json` parses as JSON. A waiting item, if any, now has `subject`
   (`mother://job/<id>`), `states` and `facts`, not `job_id`.

## The one intended behaviour change

When two jobs share a PR (a fix-up job landing on an existing PR), one report of the merge now tells
both jobs' focuses, because both claimed the PR. Before, each was told when the tracker reported for
its own job. Each is still told exactly once.

## Rollback

Reinstalling the previous build is not enough by itself. The new build writes waiting items in a
shape the old build cannot read; the old build would treat the whole file as unreadable, keep it as
a `.bak`, start silent, and lose the focus switches. So, with the daemon stopped:

1. Restore `~/.nostromo/mother-notices.json.pre-jonesy` over `~/.nostromo/mother-notices.json`.
2. Check out the commit before #555, then `make install-daemon` (operator, plain terminal).

Jobs that changed between the backup and the rollback are then announced once by the old build's
restart check, which is the correct behaviour, not a duplicate.

## What was and was not tested

- Tested: the notice engine's 150 tests (CI and locally), and the whole Rust, Swift, Mac and Python
  suites in CI on the PR head.
- **Not tested: anything on a real Mac with a real daemon.** No install, no restart, no live
  session, no real Mother feed, no relay. Step 3 is the first time this runs for real.
- Reading a store written by the previous build is covered by a test that rewrites the file by hand,
  not by a file from a real host. The backup in step 2 is there for that reason.

## Known limits (not bugs to fix during the switch)

- Claims are held in memory. They are rebuilt from the job records at startup and on every feed
  pass.
- PR outcomes are deduplicated twice: Jonesy's staged events, and the older per-job `pr_final`
  guard kept in front for parity.
- Which PRs the tracker polls is still decided from job records, not from claims.
- The windows and caps are constants in `jonesy-core`.

## If something is wrong

Stop and report; do not patch on the host. Useful facts: the log lines, the job id and focus tag,
the job's notice record (status, reason, history), and the focus's entry under `focuses` in
`mother-notices.json`. A wrong or missing notice is a `state.rs` / `source.rs` question on the
Nostromo side or a `jonesy-core` question; `jonesy-core/tests/delivery.rs` and `tests/hub.rs` state
each rule as a test.
