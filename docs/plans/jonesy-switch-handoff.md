# Hand-off: switching a host's notice engine onto Jonesy

**Written:** 2026-11-28, by the session that built it (a cloud container, not a Mac).
**For:** a Nostromo session on the host being switched (first: Kobe), and the operator.
**Status:** the first change (#555) is merged and was installed and checked on Kobe on 2026-11-28.
The second (#559, the relay as a source) is merged and was installed on Kobe the same day; its two consumers
(the Perri queue and the authored-PR list) are still being verified. This document is the
procedure for any later step and for the next host: Sendai, then Tokyo if it needs it.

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

| | PR | State | Notes |
|---|---|---|---|
| Jonesy | thehammer/jonesy#1 | merged (`e6099ef`) | 36 tests |
| Nostromo | thehammer/nostromo#555 | merged; installed on Kobe | 148 existing notice tests unchanged, 2 added |
| Jonesy | thehammer/jonesy#3 | merged (`1314718`) | the relay's event vocabulary |
| Nostromo | thehammer/nostromo#559 | merged; installed on Kobe | the relay as a source |

Nostromo pins `jonesy-core` and `jonesy-github` by git revision. Read the current pin from
`Cargo.toml` (`grep -n jonesy Cargo.toml`); it is the merge commit of a Jonesy PR on Jonesy's `main`.

## Step 1: land the Nostromo PR (operator)

Merge the Jonesy PR first, then re-pin Nostromo to the resulting commit on Jonesy's `main`. A later
change to Jonesy reaches Nostromo only when the two `rev` values in `Cargo.toml` are moved (then
`cargo check --lib`, so `Cargo.lock` follows). Wait for CI on the Nostromo PR, then merge it.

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
   blocks it, stop and tell the operator. A global `url.git@github.com:.insteadOf https://github.com/`
   rewrite makes cargo's built-in fetcher use SSH, which fails with "no authentication methods
   succeeded" (it did on Kobe, for Jonesy and then for Hudson). The repository's `.cargo/config.toml`
   sets `net.git-fetch-with-cli = true`, so a checkout that has it should not hit this. If a checkout
   predates it, run `CARGO_NET_GIT_FETCH_WITH_CLI=true cargo fetch --locked` once. That puts the
   dependencies in the cargo cache, and after that `make daemon` and `make install-daemon` work
   offline with the default fetcher. An environment variable set in this session is not set in the
   operator's terminal, so do not rely on it for the install. A failed build stops
   `make install-daemon` before the restart guard, so nothing restarts.
3. Build without installing: `make daemon`. Report any failure verbatim.
4. Back up the notice store: copy `~/.nostromo/mother-notices.json` to
   `~/.nostromo/mother-notices.json.pre-jonesy`. This is the rollback file (see "Rollback"). Do not
   install without it. Take it as late as you can, right before the operator installs: the daemon
   is still running, and any switch or job change after the backup is lost on rollback. Give each
   install its own backup, named for the change it precedes (`.pre-jonesy` for the first,
   `.pre-559` for the second), so a later rollback can restore the right one.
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
6. `~/.nostromo/mother-notices.json` parses as JSON. A waiting item, if any, has `subject`
   (`mother://job/<id>`), `states` and `facts`, not `job_id`, **after the next store write**.
   Loading an old-shape file does not mark the store dirty, so until something writes it an old
   `job_id` item is still on disk and still reads fine. That is not a failed migration.

## The one intended behaviour change

When two jobs share a PR (a fix-up job landing on an existing PR), one report of the merge now tells
both jobs' focuses, because both claimed the PR. Before, each was told when the tracker reported for
its own job. Each is still told exactly once.

## Rollback

Reinstalling the previous build is not enough by itself. The new build writes waiting items in a
shape the old build cannot read; the old build would treat the whole file as unreadable, keep it as
a `.bak`, start silent, and lose the focus switches. So, with the daemon stopped:

1. Restore the backup you took before the install being undone over
   `~/.nostromo/mother-notices.json`.
2. Check out the commit before the change being undone, then `make install-daemon` (operator, plain
   terminal).

Which backup and which commit depend on what is being undone. To undo only the second change
(#559, the relay as a source), reinstall the build before it; its description says the store format
did not change, so the restore is a precaution, with `mother-notices.json.pre-559`. To undo the first
change (#555), restore `mother-notices.json.pre-jonesy` and check out the commit before #555. That
also undoes #559, which sits on top of it.

The old build's restart check compares each job against the backup. Jobs that changed after the
backup are announced once. That includes jobs the new build had already told: for those it is a
duplicate. It is harmless and happens once, and it is why a late backup is better than an early one.

## What was and was not tested

- Tested: the notice engine's 150 tests (CI and locally), and the whole Rust, Swift, Mac and Python
  suites in CI on the PR head.
- **Kobe, 2026-11-28: installed and checked on a real host.** For the first change (#555): daemon up
  with no errors, nothing re-announced, switches and store intact, and live notices for a job's
  queued-to-succeeded run, a cancel, a PR opening and a PR merge, each told once. For the second
  (#559): daemon up with no errors and the relay connected and subscribed; its two consumers were
  still being checked with a live event. Only Kobe has run it. **Sendai and Tokyo have not.**
- Reading a store written by the previous build is covered by a test that rewrites the file by hand,
  and on Kobe by a store that carried over untouched (it had no waiting items). A store with waiting
  items from a real host has not been loaded by the new build, which is why the backup in step 2 is
  still there.
- A merge reached the focus about 2.5 minutes after it happened on Kobe. Whether that is the
  relay or the `gh` poll, and whether it changed with the second change, has not been measured.
- A running Mother job survived a `nostromd` restart on Kobe (2026-11-29): its runner and its `claude` process kept going and it was still listed as running afterwards. Whether the job's connection to the daemon's MCP reconnected was not checked.

## Known limits (not bugs to fix during the switch)

- Claims are held in memory. They are rebuilt from the job records at startup and on every feed
  pass.
- PR outcomes are deduplicated twice: Jonesy's staged events, and the older per-job `pr_final`
  guard kept in front for parity.
- Which PRs the tracker polls is still decided from job records, not from claims.
- The windows and caps are constants in `jonesy-core`.
- A merge in a repository the GitHub relay does not cover (anything outside its organisation) reaches a focus only when Mother's PR tracker polls: about every minute for two hours after the job finished, then every five minutes (#576). Before that it was always every five minutes.

## If something is wrong

Stop and report; do not patch on the host. Useful facts: the log lines, the job id and focus tag,
the job's notice record (status, reason, history), and the focus's entry under `focuses` in
`mother-notices.json`. A wrong or missing notice is a `state.rs` / `source.rs` question on the
Nostromo side or a `jonesy-core` question; `jonesy-core/tests/delivery.rs` and `tests/hub.rs` state
each rule as a test.
