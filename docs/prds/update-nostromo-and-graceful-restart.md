---
node_id: update-nostromo-and-graceful-restart
title: "Update Nostromo from inside Nostromo, and restart without cutting work off"
grain: goal
status: framing
parent_id: null
created: 2026-10-06
updated: 2026-12-03
---
# PRD: Update Nostromo from inside Nostromo, and restart without cutting work off

**Author:** Ada
**Status:** Draft 2026-12-03. Nothing decided by the operator yet. The product calls I made are under "Decisions for the operator". Archie plans slice 1 once those are confirmed.
**Source:** the operator, 2026-12-03: "What would it take to be able to trigger the `git pull --ff-only && make install-daemon && make mac-install` something we could trigger and run from inside Nostromo? I can't do it from a terminal since that kills the terminal, but could we do it in a way that wasn't clobbered by the daemon restart, and perhaps even monitored the completion/restart? Anything we could do so restarting the daemon handed off or let finish instead of killed active background jobs and terminals?"
**Builds on:** `docs/daemon-restart-orphans.md` (what a stop does to sessions today), `docs/terminal.md` ("Guarded restart", "Daemon stopped", Run Command), `docs/operator-app-trust.md` (the pin, the installed-app check), `docs/app-control.md`, `docs/prds/run-a-command-and-click-to-run.md` (the person-only gate), `docs/device-activity.md` (primary-first upgrade order).
**Relation to `docs/prds/nostromo-self-hosting.md`** (2026-10-06, never planned): that PRD wanted *agents* to install builds and sessions to survive a restart mid-turn. This PRD is the human-started, honest-about-loss version that can ship now. It supersedes that PRD's install sections (B, F) for the human path; its survival bet (A2) becomes slice 3 here, as an option. See D2.
**Surface:** the Mac app, updating the Mac it runs on (its local daemon and itself). Nothing here can be started from an agent, an MCP tool, app-control, a phone, a tablet, a TCP peer or a satellite.

> Three slices. (1) **Update Nostromo**: one action that pulls, builds, swaps,
> restarts, relaunches and confirms, and survives its own restart. (2) **Drain
> and resume**: wait for work to finish, then bring it back afterwards. (3)
> **Survival across a restart**: written up as an option only, not planned.
> Criteria marked **ambitious bet** are wanted as written; flagged, not softened.

---

## Problem

Updating Nostromo is three commands (`git pull --ff-only && make install-daemon && make mac-install`) and a relaunch. The operator cannot run them from inside Nostromo: every Nostromo terminal is a child of the daemon, so the daemon restart in step two kills the terminal running step two, and steps three and four never happen. He has to open Terminal.app, run them by hand, quit and relaunch the app, and check for himself that the new build is the one running. Nothing in Nostromo shows which commit the daemon or the app was built from.

Worse, the restart cuts off whatever was running, with no warning. On 2026-12-03 a daemon restart ended an in-flight PRD agent and two background merge scripts. The operator was not told beforehand, and nothing recorded what had been running. The conversations came back (the harness kept the transcripts, so resuming was possible), but he had to notice the loss and reconstruct what to resume.

## Audience

The operator alone, at the Mac whose Nostromo he is updating (Sendai or Kobe). Typical moment: a batch of PRs has just merged (several a day on a busy day), he wants them running, and several focuses are mid-work: an agent writing a doc, a review running in the background, a merge script, a couple of terminals. He wants to press one thing, keep working while it builds, and come back to "updated, and here is what was interrupted". He never updates from the phone, and agents never update for him.

## What exists today (grounded in `origin/main` 7164803e)

- **The commands.** `make install-daemon` builds the daemon, guard, MCP bridge and CLI, runs the restart guard, stages and signs each binary beside the old one and renames it into place (never an in-place copy), then has launchd stop and start the service (`launchctl bootout`, wait up to ~5 s, `bootstrap`). On Linux (Tokyo) `install-daemon` is `install-daemon-linux`: the same staging, then `systemctl --user restart nostromd`; Linger must be on for the daemon to outlive logout. `make mac-install` runs `make doctor` (Xcode license, first-launch tasks, Metal toolchain; read-only, prints the fix for each FAIL), builds the Release app, signs it, swaps it into `/Applications` by rename (a failed copy leaves the old app), and rewrites the operator pin. The daemon re-reads the pin on every connection, so the app install needs no daemon restart, but the app must be relaunched.
- **What a stop kills.** Every session's `claude` process leads its own process group. On stop the daemon sends each group SIGTERM, waits 3 s, then SIGKILL (about 4.5 s in all). Background shells, dev servers, subagents and anything else an agent started go with it. Local terminals are hung up and end with "[process ended: Nostromo daemon restarted]" plus Restart and Close. Remote (ECS) shells close. Run Command runs are killed and audited `daemon_restarted`. Message queues, follows, staging lists and Run Command records are memory only and are lost. On Linux the unit's stop also ends everything left in the service's control group, so anything the daemon starts, however detached, dies with it unless it is started outside the service. Mother's runner and broker are separate services and are untouched.
- **What comes back.** Each conversation resumes with `--resume` and the same session id when its focus is used again. The turn in progress is lost and the agent is told nothing. Pane layouts and the focus registry are persisted. A terminal pane comes back as an ended pane with its old scrollback visible, never as a live prompt. The Mac app reconnects on its own (1 s to 30 s backoff) and keeps its windows.
- **The restart guard** (`bin/nostromo-restart-guard`, tested by `tests/daemon_restart_guard.rs`). `make install`, `install-daemon` and `uninstall-daemon` run it first. It asks the running daemon, as an ordinary client, which **remote (ECS) shells** are open (`nostromd remote-shells`): exit 0 none, 2 no daemon, 3 some open, 4 no usable answer. It refuses on 3 and 4 unless `FORCE=1`. It looks at nothing else: busy sessions, background tasks, local terminals and Run Command runs are not checked, listed or recorded.
- **Build commit.** The daemon logs its commit at startup (`nostromd starting … commit=<short sha>`), and `nostromo --version` prints it. The `welcome` frame carries the protocol version, pid and features, but no commit, and the Mac app shows neither its own commit nor the daemon's.
- **What the daemon can already see is busy.** Whether a session is mid-turn; each session's background tasks as the CLI reports them (the Background activity popover, with Stop); each terminal and whether it is remote; Run Command runs in progress; follows.
- **Precedent: `mother upgrade`.** Owner-only (refused from an agent session, a worker or a non-TTY stdin). On a clean `main` checkout it drains (no new jobs), waits for running jobs to finish (timeout leaves drain on and pulls nothing), `git pull --ff-only`, rebuilds, restarts, verifies a new pid and a working status, undrains, and prints old and new commit. Any failure names the step. This PRD wants the same shape, with a window instead of a TTY.

---

## Slice 1: Update Nostromo

### The experience

**Nostromo ▸ Update Nostromo…** opens a sheet. Opening it fetches `origin` (a few seconds, with a spinner) and then shows **the plan**:

- **Checkout:** the full path of the repo checkout it will update, and its branch. (Where this comes from: D5.)
- **Running now:** "Daemon `a1b2c3d` · App `a1b2c3d`" (they can differ; both are shown).
- **Will install:** `origin/main` at `e4f5a6b`, and the list of commits that will be pulled, newest first: short sha, subject, PR number when the subject has one, author. More than 20 are collapsed behind "and N more". (Perri verdicts and merge state: D4.)
- **What it does,** in plain words: "Pulls these commits, builds the daemon and the app while everything keeps running, then restarts the daemon, installs the app and relaunches Nostromo. Takes about N minutes." (N is the last update's duration, or nothing the first time.)
- **What the restart will stop** (the pre-flight; see below).
- **Update** and **Cancel**. Cancel is the default button; Update needs a click or ⌘Return.

**Refusals.** The plan is replaced by one sentence saying why, and Update is disabled, when:

| Condition | Wording |
|---|---|
| no checkout found | "No Nostromo checkout found. Set it in Settings ▸ Updates." |
| not on `main` | "The checkout is on `feat/x`, not main. Switch it to main to update." |
| uncommitted changes | "The checkout has uncommitted changes (3 files). Commit or stash them to update." The files are listed. |
| local `main` has commits `origin/main` lacks, or the two have diverged | "Local main has 2 commits that are not on origin/main. Updating only fast-forwards." |
| fetch failed | "Couldn't reach origin: <first line of the error>." with Retry. |
| up to date | "Up to date: daemon and app are `e4f5a6b`." (If either is behind the checkout's commit, the sheet offers the update anyway: "The app is `a1b2c3d`; the checkout is `e4f5a6b`.") |
| `make doctor` fails | Each FAIL line and its "next step" command, for him to run in a terminal. Nothing is run for him. |
| an update is already running | the progress of the running one, instead of a new plan. |

**Pre-flight: what the restart will stop.** A list grouped by kind, each row naming its focus:

- remote shells, first and in red: "Remote shell: carefeed production api (open 40 min)";
- sessions mid-turn: "Claudia in nostromo: working (12 min)";
- background tasks: "Perri: 2 background tasks (review agent, merge script)";
- terminals with something running in the foreground: "Terminal in Cody: `cargo test` running"; idle terminals are counted on one line ("3 idle terminals end and can be restarted");
- Run Command runs in progress; follows.

Above the list, one fixed line: "Conversations come back after the restart. Turns in progress, background tasks, terminals and remote shells do not." When nothing is busy the list reads "Nothing is running that the restart would stop." With a remote shell open, the button reads **Close 1 Remote Shell and Update**: the same rule as the guard's `FORCE=1`, made explicit.

The list is re-taken immediately before the restart. Whatever was actually stopped is recorded and shown in the result (below). In slice 1, Update means go: the restart does not stop to ask again, even if new work started during the build. (Slice 2 adds waiting.)

**While it runs.** The sheet becomes a progress view, which can be closed and reopened from the same menu item (it then reads "Updating Nostromo…"), and a small "Updating" indicator shows in the window toolbar. Phases, each with a tick, a spinner or a cross and its duration:

1. **Pull** (fetch and fast-forward to the commit shown in the plan, never a newer one that arrived since);
2. **Build daemon**;
3. **Build app**;
4. **Restart daemon** (swap the binaries, restart);
5. **Install app**;
6. **Relaunch app**;
7. **Confirm**.

Every build finishes before anything is replaced: **the running daemon and the running app keep serving, unchanged, through phases 1 to 3.** The operator keeps working; the only cost is CPU. A **live log** under the phases shows the last 200 lines of output, with **Show Full Log**.

**Failure before the swap** (phases 1 to 3): nothing is replaced, nothing is restarted, nothing is interrupted. The phase shows a cross and the last 20 lines of its output: "Build app failed. Nothing was installed; Nostromo is still running `a1b2c3d`. The checkout is now at `e4f5a6b`." with **Show Full Log**, **Retry** and **Close**.

**Failure at the restart** (phase 4): the new daemon does not come up healthy (it does not answer a connecting client) within 30 s. What happens next is D3. Recommended: the previous binaries are put back automatically and started; the result says "The new daemon didn't start. Nostromo put back `a1b2c3d` and it is running. Nothing else was installed." When even that fails, the result names one command the operator can run in a terminal to restore it.

**Failure at app install** (phase 5): the daemon is new and the app is old. After reconnecting, the old app says: "The daemon updated to `e4f5a6b`, but the app could not be installed: <reason>. You are running app `a1b2c3d` against daemon `e4f5a6b`." with Show Full Log and Retry App Install.

**The app's relaunch** (phase 6). The app cannot replace itself while it runs, so the updater does it. Two seconds before, the progress view says "Nostromo will relaunch to finish updating." The updater quits the old app and opens the new one from `/Applications`. Windows come back the way they do after any relaunch. **The new app's first screen shows the result.** An unsent draft is lost only where an ordinary relaunch loses it today; the countdown line says so if any window has one.

(Grounding: once the new app is in `/Applications`, the old running app no longer passes the installed-app check, so it can show progress but cannot act as the operator app. This is why the app swap comes last, immediately before the relaunch.)

**Confirm** (phase 7) passes only when the new daemon reports commit `e4f5a6b` and the relaunched app reports the same. The **result**, shown as a sheet in the new app: "Updated to `e4f5a6b` (14 commits, 6 min 12 s). Daemon `e4f5a6b` · App `e4f5a6b`." followed by **what the restart stopped** (the final pre-flight list, as it was at the restart) and Show Full Log. From then on, **Nostromo ▸ About Nostromo** shows both commits, and says so plainly when they differ.

**Sleep, logout, reboot.** The update survives the Mac sleeping: on wake it carries on from where it was, and the progress view says the phase was paused while asleep. A build cut off by sleep is retried once. A logout or reboot mid-update never leaves a half-swapped state: the next launch of the app shows the last update's outcome ("Interrupted during Build app; nothing was installed" or "Interrupted after the daemon restarted; the app was not installed", with Retry).

**One at a time.** A second Update while one runs (from the same app, another window, or anything else) is refused with the running update's progress.

**Logs.** One log per update, kept for the last 20 updates. The result and the progress view show its path.

### Trust and safety

This action runs code from the repo (a Makefile) as the operator. It is gated the same way as Merge, Act-accept and Run Command, and tighter in one respect: there is nothing to edit.

- **Only the verified operator app, only a person's gesture.** The menu item and the Update button pass `HumanGesture.permit` (a chosen menu item counts). A synthetic click or key, an app-control action and an Accessibility press from automation do nothing and are reported, outside the QA instance.
- **No other door.** No MCP tool, agent, slash command, app-control command, phone, tablet, TCP peer or satellite can start an update, by any wire request. A start request reaches the daemon only from a connection verified as the operator app, carrying the operator nonce.
- **Nothing an automation can change.** The sheet has no editable text: what runs is fixed (pull, build, install, relaunch), the checkout path is shown but set only in Settings, behind the same gesture gate. The PR #632 hole (app-control typing into the Run Command field before a person presses Run) cannot exist here, because there is no field. The only input is the commit range the operator saw, and the update installs exactly that range: if `origin/main` moved after the plan was shown, it installs the commit shown, not the newer one.
- **The checkout itself.** Uncommitted changes, another branch, or local commits are refused (above), so an agent cannot get code run by editing or committing in the checkout. Only `origin/main` is ever pulled (D4).
- **Audit.** Every start, phase result, finish, rollback and refusal is recorded: from and to commits, number of commits, outcome, the phase that failed, duration, gesture, and for a refusal the code and the channel or peer that asked. Never log output.

### Acceptance criteria: slice 1

1. Nostromo ▸ Update Nostromo… opens the sheet showing the checkout path and branch, the running daemon's and app's commits, the target commit and the list of commits that would be pulled.
2. With the checkout on another branch, with an uncommitted change, with a local commit not on `origin/main`, and with a diverged history, the sheet shows the matching refusal and Update is disabled. Nothing is pulled.
3. With `make doctor` failing, the sheet shows each FAIL line with its next step, and Update is disabled.
4. With nothing to pull and both builds current, the sheet says "Up to date" with the commit, and Update is disabled.
5. The pre-flight lists, by focus, every session mid-turn, every session with background tasks (and how many), every terminal with a foreground process, every Run Command run in progress and every remote shell, and the fixed line about what comes back.
6. With a remote shell open, the button reads "Close 1 Remote Shell and Update".
7. Through phases 1 to 3 the running daemon keeps the same pid and commit, sessions keep streaming, and terminals keep working. A test pins this: a session streaming at Go is still streaming, uninterrupted, when phase 3 ends.
8. A build failure (a test may plant one) leaves the old daemon running with the same pid and the old app installed, and the result says so, with the failing phase's output.
9. **The updater survives the daemon restart and the app's relaunch.** Test: start an update whose daemon and app builds are stubs; kill the old daemon at the swap the way launchd and systemd stop it, and quit the app; the update still reaches Confirm and writes its result. Run on macOS and on Linux.
10. After a successful update, the new daemon and the relaunched app each report the target commit, the result sheet shows it with the list of what was stopped, and About Nostromo shows both commits.
11. A new daemon that does not answer within 30 s triggers the D3 behaviour; under the recommendation, the previous daemon is running again within a further 30 s, and the result says so.
12. If the app install fails after the daemon restarted, the old app reconnects and states both commits and the failure.
13. A second update while one runs is refused, from any route, and shows the running one's progress.
14. The Update button, the menu item and ⌘Return do nothing for a synthetic event or an app-control action (outside the QA instance), and the refusal is reported.
15. An update start sent by an MCP tool, an agent's own socket connection, a device, a TCP peer or a satellite is refused `not_operator_app` (or the matching existing code), audited, and nothing runs.
16. With `origin/main` advanced after the plan was shown, the update installs exactly the commit the plan showed.
17. Sleeping the Mac during phase 2 and waking it: the update finishes, and the progress view shows the pause.
18. A reboot during phase 2 leaves the old daemon and app installed; the next app launch shows "Interrupted during Build daemon; nothing was installed".
19. Each update leaves one log, the last 20 are kept, and the audit records start, phases, finish and refusals with no output text.

---

## Slice 2: Drain, then resume

### The experience

**The pre-flight gains a choice.** When anything is busy, the plan offers **Wait for Work to Finish** (the default when something is busy; D6) beside **Update Now**. Waiting starts after the builds succeed, so a failed build never made anyone wait.

**What "busy" means, and when it is done:**

| Kind | Busy while | Done when |
|---|---|---|
| a session | a turn is in progress | the turn ends |
| a session's background tasks | the CLI reports a task running | each reported task ends |
| a terminal | a process other than the shell is in the foreground | the shell is back at its prompt |
| a Run Command run | running | it exits |
| a remote shell | open | never: remote shells never count as finished; the drain lists them and the operator must close them or choose to close them |
| a follow | — | not waited for; it ends with the restart and is listed |
| Mother jobs | — | not affected, not listed |

While draining, **no new turn starts**: a message sent to an idle session waits in its queue, and the queue is carried across the restart (today it is lost). Background tasks and terminals are not blocked: Nostromo cannot hold back a shell, so a terminal that starts something new simply stays busy.

**The drain view** lists what is still busy, live, each row ticking off as it finishes, with how long the drain has waited. **Restart Anyway** (one click, with the list of what it will stop) and **Cancel Update** (the new build is kept, nothing is installed, turns start again). After 15 minutes (D6) the view asks once: "Still waiting for 2 things. Restart anyway, or keep waiting?" It never restarts on its own.

**After the restart, things come back, honestly:**

- **Sessions.** Every session that was mid-turn or had background tasks when the restart came (whether drained or cut off) is resumed automatically, in the same focus and the same conversation, and given one short injected notice. It follows the existing injected-notice conventions (a `<nostromo-…/>` tag plus one sentence; information, not instructions), for example: `<nostromo-daemon-restart reason="update" interrupted_turn="true" background_tasks_lost="2"/>` "Nostromo restarted to update. Your last turn was cut off and 2 background tasks were stopped; check their state before relying on them." A session that finished cleanly in the drain gets no notice and no turn. Resumes start at most 3 at a time, a few seconds apart (D7). A focus can opt out of auto-resume (focus menu: "Resume Automatically After Restarts", on by default); an opted-out session gets the notice on its next message instead.
- **Messages queued during the drain or the restart** are delivered after the resume, once, in order.
- **Terminals.** Each terminal that was open comes back as a pane in the same place, with a **new shell in the same directory** and the old scrollback above it, marked by one dim line: "— Nostromo restarted at 2:41 pm. Above is history; the shell below is new. —". What ran before is not running. The pane never suggests otherwise. Remote shells do not reopen (they need a fresh request and confirm, as today) and their pane says so.
- **Not restored, and said so in the result:** live processes (background tasks, dev servers, foreground commands), shell state (variables, `cd`s, history not yet written), SSH and remote sessions, follows, staging lists and Run Command runs.

**Restarts that are not updates.** The same drain applies to any restart started from the app: a new **Nostromo ▸ Restart Daemon…** item shows the pre-flight and offers Wait or Restart Now (D8).

**Restarts started from a terminal** (`make install-daemon` typed by hand, a crash, launchd's own restart). The daemon cannot drain what it was not told about, but it can remember. On a stop signal it records what was busy (the same list as the pre-flight). On the next start, the app shows: "Nostromo restarted at 2:41 pm. These were cut off:" with the list and **Resume These** / **Dismiss**. Resume These does what the automatic resume does. On a hard kill, the record is whatever was last known (taken at least every 30 s), labelled "as of 2:40 pm". The restart guard also lists busy sessions and background tasks when run from a terminal, as a warning, without refusing (D9).

### Acceptance criteria: slice 2

20. With a session mid-turn, Wait for Work to Finish holds the restart until the turn ends, then restarts without the operator doing anything.
21. During the drain a message sent to an idle session is queued, not started, and is delivered once, in order, after the restart.
22. A session with a reported background task holds the drain until the CLI reports it finished.
23. A terminal running `sleep 30` holds the drain until it returns to the prompt; an idle terminal does not.
24. The drain view lists what is still busy and updates live. Restart Anyway restarts at once; Cancel Update installs nothing and lets turns start again.
25. At 15 minutes (shortenable in tests) the drain asks once and does not restart on its own.
26. After a restart, a session that was cut off mid-turn is resumed in the same focus and conversation and receives exactly one restart notice, naming the number of background tasks lost. A session that finished cleanly receives nothing.
27. Twelve sessions to resume start at most 3 at a time.
28. A focus with auto-resume off is not resumed; its next user message carries the notice.
29. A terminal open at the restart comes back with a new shell whose `pwd` is the old directory, the old scrollback above the history marker, and no live-looking prompt from before.
30. After a hand-typed `make install-daemon` (SIGTERM), the next start offers "Resume These" with what was busy; after `kill -9`, it offers the last record with its time.
31. Restart Daemon… shows the pre-flight and the drain, gated by the same person-only rule as Update.
32. The result after any app-started restart lists what was stopped and what was not restored, and no row claims a process survived.

---

## Slice 3 (option only, not planned): work that survives the restart

**What it would give.** A restart that the operator does not notice: terminals keep their live shells and running commands, sessions keep streaming mid-turn, background tasks keep running. This is `nostromo-self-hosting.md`'s A2 bet, and the precondition for its 2026-10-07 owner decision (agents may restart without asking once survival passes a 20-restart test).

**Two shapes, for Archie to weigh if it is ever picked up:**

- **A holder.** A small, rarely updated process owns the terminals' PTYs and the session processes; the daemon is a client that reconnects after its restart and re-attaches (the tmux model). Preserves terminals, running commands, sessions and their background tasks. Risks: a second long-lived process whose own update has today's problem; every pipe and PTY crossing a new boundary; the holder becomes the thing that must never crash; two places where trust checks must agree.
- **Replace in place.** The daemon starts its successor and hands it the live children and their file descriptors before exiting. Preserves the same set while no holder exists. Risks: a hand-off that half-works leaves orphaned or doubly-owned children; launchd and systemd treat the successor as a new instance and stop the old one's children unless told otherwise; harder to test than a reconnect.

**What would make it worth doing:** updates or restarts happening more than about once a day, slice 2's drains regularly waiting for long builds or reviews, or the operator wanting agents to update Nostromo themselves. Until then, slices 1 and 2 remove the surprise and the reconstruction, which were the actual pain.

---

## Interactions with work in flight

- **Run Command** (#626 merged; #631, #632 in review). A running command is a daemon child and dies at the restart; the pre-flight lists it, and slice 2 waits for it. The updater must not run as a Run Command run, because the restart would kill it.
- **The Act tier.** A device can never start an update or a restart, and an update touches nothing a device can do. A device connected through this Mac sees its focuses go offline and come back, as with any restart.
- **Caller identity (planned fix).** Slice 1 does not depend on it: no agent, honest or not, can start an update. Slice 2's resume notices go to sessions by focus as recorded by the daemon, not as claimed by a session.
- **The event plane and Mother.** Neither needs to be told a restart is coming: Mother is unaffected, and focuses subscribed to events are covered by the drain and the resume notice. Event subscriptions are configuration and come back on their own.
- **Satellites and the primary.** See D1.

## Out of scope

- Updating another machine from this one, in v1 (D1). The primary never tells a satellite to run code, and agents never run commands on remote hosts.
- Any agent, MCP tool, scheduled trigger or device starting an update or a restart (D2).
- Updating from a branch other than `main`, a dirty tree, a pull request head, or a specific older commit (rolling back by choice). Installing a branch build stays a terminal task.
- Automatic or scheduled updates, and "update available" notifications.
- iOS and iPadOS app installs, Claude Code updates, and Mother's own update (`mother upgrade` stays as it is).
- Live survival across a restart (slice 3).
- Keeping unsent drafts across the app relaunch, beyond what a relaunch keeps today.

## Product risks

- **A half-installed state.** New daemon with old app, or the other way round, after a failure in the middle. Mitigation: build everything before swapping anything, swap the app last, always show both commits, and name exactly what was and was not installed.
- **An update that breaks the app showing its progress.** A new daemon the old app cannot talk to, or a new app that crashes at launch, hides the result. The updater must survive both and leave its result where the next working app (or the log) can show it. Rollback (D3) covers the daemon. A new app that crashes at launch is the case with no in-app answer: the result log and the one-command recovery are the floor.
- **Trust.** This is the most powerful button in the app: it runs whatever `main` contains. The protections are that only `origin/main` is pulled, the exact commits are shown first, and only a person's gesture in the verified app starts it. If `main` itself is compromised, this button runs it; so does the operator's terminal today.
- **Habituation.** If updates are frequent and the pre-flight is long, it stops being read. Keep the list short (idle things on one line) and put what is lost in the button's own words when it matters (remote shells).
- **Over-promising on resume.** If a resumed agent believes its background task is still running, it builds on nothing. The notice must say what was lost, and terminals must never look live when they are not.
- **The wrong order across hosts.** A satellite updated before the primary can send frames the primary does not yet understand (`docs/device-activity.md`). D1's warning is the mitigation.

## Decisions for the operator

Each has my recommendation and the main alternative. Confirm or overturn them in one pass.

- **D1. Which machines.** Recommend **this Mac only** in v1 (its daemon and its app), plus a warning in the plan when the primary (Tokyo) is behind the commit being installed: "Tokyo runs `a1b2c3d`. Update Tokyo first if these commits change what satellites send." That needs the primary to report its commit to satellites. Updating Tokyo stays a terminal task (`make install-daemon-linux`). A later "update the others" needs each host to run its own update on its own operator's gesture; the primary cannot tell a satellite to run code under today's rules. *Alternative:* an Update Tokyo action on the Mac app that drives the primary's update remotely, which needs a new trust rule for one host running code on another.
- **D2. Agents and the self-hosting PRD.** Recommend **never an agent**, permanently for this action, and recording that this supersedes `nostromo-self-hosting.md` sections B and F for installs; its 2026-10-07 decision (agents may restart once survival is proven) stays parked with slice 3. *Alternative:* keep the agent path open now as "an agent may ask, and the operator approves in a sheet", which would reintroduce the app-control and identity questions this PRD designs out.
- **D3. When the new daemon won't start.** Recommend **automatic rollback** to the previous binaries (kept until the next successful update), one attempt only, then the one-command recovery line. *Alternative:* no rollback, stop and show the recovery line; simpler, but leaves the operator with no Nostromo until he types it.
- **D4. What the plan shows about the commits, and where from.** Recommend pulling **only `origin/main`**, and showing sha, subject, PR number and author, without Perri verdicts or check states (they are merged commits; `main`'s gate already required them). *Alternative:* show each PR's Perri verdict and warn on any commit not merged through a PR.
- **D5. Which checkout.** Recommend: the checkout is set once in Settings ▸ Updates (gesture-gated), pre-filled with `~/Code/nostromo` when that is a Nostromo repo; the plan always shows the full path. *Alternative:* discover it from the installed daemon's build each time, which breaks when the last install came from a worktree.
- **D6. Default when work is busy (slice 2).** Recommend **Wait for Work to Finish** as the default button, asking (never forcing) after 15 minutes. *Alternative:* Update Now as the default, with waiting as the opt-in.
- **D7. Auto-resume.** Recommend auto-resuming only sessions that were cut off (mid-turn or with background tasks), at most 3 at a time, with a per-focus opt-out, on by default. *Alternative:* never resume automatically; show the "Resume These" list after every restart and let him pick.
- **D8. Restart Daemon… in the app.** Recommend adding it, with the same pre-flight and drain, so a plain restart stops being a terminal task too. *Alternative:* updates only; restarts stay in the terminal.
- **D9. Hand-typed restarts.** Recommend the daemon records what was busy on any stop and offers "Resume These" on the next start, and the restart guard **warns** about busy sessions and background tasks without refusing. *Alternative:* make the guard refuse on busy work, like remote shells, with `FORCE=1`; safer, but it would refuse most of his manual installs.

## Addendum: operator's decisions (2026-12-03)

"All fine": D1–D9 are confirmed as recommended. In particular: this Mac only (D1); **never an agent, permanently**, which supersedes the install sections (B and F) of `docs/prds/nostromo-self-hosting.md`; its 2026-10-07 decision about agents restarting the daemon stays parked with slice 3 (D2); one automatic rollback, then a one-command recovery line (D3); pull only `origin/main` and show sha, subject, PR number and author, without Perri verdicts (D4); the checkout is set once in Settings, pre-filled with `~/Code/nostromo` (D5); the default when work is busy is to wait, asking after 15 minutes (D6); auto-resume only sessions that were cut off, three at a time, with a per-focus opt-out (D7); a "Restart Daemon…" item with the same pre-flight and drain (D8); restarts typed in a terminal record what was busy and offer "Resume These" on the next start; the guard warns but does not refuse (D9). Ready for Archie.
