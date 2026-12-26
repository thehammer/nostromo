---
node_id: live-daemon-settings
title: "Change daemon settings live, without restarting the daemon"
grain: goal
status: blocked
parent_id: null
blocked_on: [operator]
blocked_reason: "Decisions open in the PRD: see Status line"
created: 2026-12-03
updated: 2026-12-03
---
# PRD: Change daemon settings live, without restarting the daemon

**Author:** Ada
**Status:** Draft for the operator. The shape is a recommendation, not his decision: see "Decisions for the operator". Not ready for Archie until he answers them.
**Source:** the operator, 2026-12-03, relayed: "we're overdue for a live config tool". Feature doc: `.claude/features/backlog/2026-12-03-change-daemon-settings-live-without-restarting-the-daemon.md`.
**Builds on:** `docs/prds/update-nostromo-and-graceful-restart.md` (Restart Daemon…, D8; "never an agent", D2), `docs/mother-focus.md` ("Subscriptions (configured)"), `docs/prds/run-a-command-and-click-to-run.md` (the person-only gate, hidden-character rules), PR #615 (`[qa]`), PR #618 (Settings window), PR #630 (subscription reload).
**Surface:** each host's own daemon settings (`config.toml`): Tokyo (Linux primary, `~/.config/nostromo/config.toml`), Sendai and Kobe (Mac satellites, `~/Library/Application Support/nostromo/config.toml`). Nothing here crosses from one host to another.

> Recommended staging: (1) the daemon applies live keys from the file and says
> what it did; (2) a `nostromo config` command on every host; (3) Settings ▸
> Daemon on each Mac. No agent tool (option C) is built. Criteria marked
> **ambitious bet** are wanted as written; they are flagged, not softened.

---

## Problem

In four days the operator was asked to restart the daemon for each of these: `authored_prs_auto_tell`, `perri_review_wake`, `focus_subscriptions`, and `[agents.fred] starting_soon` / `starting_soon_lead_minutes`. The stand-up trigger alone took two flags, a `[[subscriptions]]` entry, a hand edit of a file under Application Support, and a restart. A restart ends every session, terminal and background task, so changing a setting costs as much as rebooting his working day.

He also cannot tell what a save did. The daemon reads the file once at start, except for two islands that already reload (`[push]` and `[[subscriptions]]`). Nothing tells him which keys took effect, which wait for a restart, or that the file he just saved would not start the daemon at all: today a file that does not parse makes the next start fail.

## Audience

The operator, at his desk, turning on a capability that a session has just built or explained ("set `perri_review_wake = true` and restart"). This happens a few times a week, in the middle of other work, often while several sessions are busy. Tokyo is reached by SSH (key-based since today) and has no Mac app. Sendai and Kobe each have the Mac app and their own daemon. Agents often know the exact key he needs and offer to set it for him.

## Today (read from `origin/main` at `3acc3135`, 2026-12-03)

- **Read once at start:** everything in `config.toml`, with two exceptions. `[push]` (primary) is re-read when needed, at most every 2 s; a file that does not parse keeps the last good table (`nostromo push host` and `push work-owner add` rely on this). `[[subscriptions]]` is followed every 5 s while `focus_subscriptions` is on: additions apply at once; removals and changes wait for two identical reads; a load is audited with counts only.
- **Already live, and already loosening:** `[push] hosts` (marking a host `personal` shows more on the phone) and `[push] phi_repos_exempt` take effect without a restart today, and are logged with names only.
- **Environment overrides the file** for `tcp_addr`, `ws_addr`, `mode`, the uplink URL and `code_root`. A file value under an override has no effect.
- **A bad value** in `[agents.*]`, a subscription or `authored_prs_exclude_orgs` is warned about and replaced by the default; a file that does not parse, or a wildcard in `phi_repos_exempt`, stops the daemon from starting.
- **Protection:** the file and its folder are protected paths in the approvals engine. An agent's write needs his click every time, and "Allow for this session" is never offered for it. `nostromo` commands are never offered a session rule either, but whether an agent's `nostromo …` command prompts at all depends on that session's permission settings.
- **The Mac Settings window** (PR #618) holds app preferences only (Keyboard). Daemon settings are not there.

## Every key, and what live would mean

Roles: **P** primary only, **S** satellite only, **all** every host. "Start" means read once at start today. Classes: **live-safe** (re-read a value, from any surface); **care** (live, but starts or stops tasks, lanes or claims); **tighten live** (the narrowing direction is live, the widening direction is not); **restart-only** (on purpose: a trust boundary, an identity or a listener).

| Key | Role | What it does | Read | What a live change needs | Class |
|---|---|---|---|---|---|
| `authored_prs_auto_tell` | all | Tells a PR's owner without a click; also claims PRs and routes relay events about them | start | Create or remove PR claims and routing; take back undelivered routed notices | care, **slice 1** |
| `perri_review_wake` | all | Wakes Perri on a review requested of him | start | Create or remove the review lane and Perri's standing claim; start or stop the login lookup | care, **slice 1** |
| `focus_subscriptions` | all | Turns the subscription lane on | start | Create or remove the lane, every subscription claim, the 5 s follow and the calendar's watched series | care, **slice 1** |
| `[agents.fred] starting_soon` | all | Fred's calendar monitor | start | Start or stop the monitor task (needs Fred enabled) | care, **slice 1** |
| `[agents.fred] starting_soon_lead_minutes` | all | Lead, 1–120 min | start | Re-read; announce at once any entry newly inside the window | live-safe, **slice 1** |
| `[[subscriptions]]` | all | Standing instructions to a focus | live (5 s) | Already live | live; action text has its own rule (below) |
| `*_poll_secs` (4), `pr_approval_suppress_secs` | all | Poll intervals, approval suppression | start | Re-read; takes effect from the next poll | live-safe, slice 1 |
| `vip_senders`, `authored_prs_exclude_orgs`, `perri_targeted_relay` | all | Highlighting, a filter, a kill switch | start | Re-read on the next snapshot or event | live-safe, slice 1 |
| `[agents.huey]` report_time, lead_minutes, model, tight_model, budgets | all | Huey's schedule and spend | start | Re-read for the next run (a raised budget is a loosening of spend) | live-safe, slice 1 |
| `authored_prs` | all | The author's-side PR list, its feature flag and relay interest | start | Start or stop a task; clients see the feature appear or vanish | care, later |
| `[agents.<name>] enabled` | all | Runs Fred, Huey, Perri or Teri | start | Start or stop an agent; its MCP tools appear or vanish in every session | care, later |
| `[[fred_accounts]]`, `google_oauth_client`, `graph_*`, `jira_*`, `github_token_path` | all | Account and credential sources | start | Rebuild sources; may need re-authentication | restart-only (low value; later at most) |
| `relay_url`, `relay_token` | all | GitHub relay connection; **the token is a secret, inline** | start | Reconnect | restart-only; the token is never shown, logged or settable by tool |
| `code_root`, `fred_state`, `perri_state`, `claude_bin` | all | Where things live | start | Every reader re-resolves paths | restart-only |
| `[push]` hosts, work_owners, phi_repos, phi_repos_exempt, enabled, grace | P | Push classification and detail | live (≤2 s) | Already live | live; work_owners and phi_repos only grow (tighten); hosts→personal and phi_repos_exempt loosen (D4) |
| `[push]` relay_url, relay_token_path, state_dir | P | Starts the push engine | start | Start or stop the engine | restart-only |
| `tcp_addr`, `ws_addr`, `pair_host` | P (tcp: all) | Listeners and pairing address | start (env overrides) | Rebind; every device disconnects; exposure can widen | restart-only |
| `mode`, `host_name` | all / S | Primary or satellite; the satellite's published name | start (env overrides mode) | Changes identity; the primary knows the host by name | restart-only (host name: re-pair) |
| `[uplink]` url, token_path | S | Which primary, with which token | start | Re-pair | restart-only |
| `[uplink]` egress | S | `work` (metadata) or `personal` | start | What leaves the Mac changes | restart-only, both directions |
| `[uplink]` phi_repos, publish_topics, device_admin, share_transcripts | S | Narrow what is published and what the primary may do | start | Re-apply the narrowing | **tighten live** (add a PHI repo, drop a topic, lower admin, stop sharing transcripts); widening restart-only |
| `[uplink]` phi_repos_exempt | S | Stops withholding built-in PHI repos | start | Widens what leaves the Mac | restart-only |
| `[terminal]` ecs_config, ecs_local, ecs_aliases_script, aws_cli | all | The remote-shell vocabulary and the AWS binary that opens production shells | start | Re-read the vocabulary | restart-only (decides what runs against production) |
| `[qa] allow_cross_focus_pane_writes` | all | Lets agents write other focuses' panes | start | n/a | restart-only, and **no tool may write it** (#615, `docs/mcp/panes.md`) |

Not in `config.toml` and not part of this PRD: the approvals engine's rules, device and satellite registrations (`nostromo device …`), and Mac app preferences.

---

## The experience

### Options, compared

| | What he does | Buys | Costs | New trust surface |
|---|---|---|---|---|
| **A. Reload from file** | Edits the file (or approves an agent's edit); the daemon applies live keys and reports what it did | Ends the restarts he hit this week, on all three hosts, with no UI | Still a hand edit of TOML; no undo without a surface | None |
| **B. Settings ▸ Daemon (Mac)** | Toggles in the Mac app | The nicest path for flags | Mac only (not Tokyo); a UI with editable fields is an app-control and synthetic-input target | Yes: a gesture-gated verb |
| **C. Agent proposes, sheet approves** | An agent asks; he approves a before/after sheet | Agents can help without file edits | A new agent-reachable verb whose whole job is changing what agents may do; the same identity and app-control questions that the Update PRD designed out (D2) | Large |
| **D. `nostromo config` CLI** | `nostromo config set perri_review_wake true` on that host | Covers Tokyo over SSH; validation, before/after, undo and history without hand-editing TOML; precedent in `nostromo push host` | Terminal-only; agents have shells, so it needs its own guard | Small, if writes require his terminal |

**Recommendation: A, then D, then B. Not C.** A removes every restart he was asked for this week and is the base the others stand on: whatever surface writes a change, the daemon applies it the same way. D is next because it is cheap, covers Tokyo, and brings undo and history. B is the most comfortable surface for the Macs, and its trust cost is known. C is not needed. An agent that knows the right change already has two routes that keep him in charge: it edits the file and he approves the write (a click every time), or it stages `nostromo config set …` in his terminal and he presses Enter and confirms the before/after himself. Building C would put a settings verb in agents' reach for no gain.

### The file is the source of truth

Every surface ends in `config.toml`. After any change the file shows what is in force (apart from keys waiting for a restart, which status names). A CLI or Settings change keeps the file's comments, order and unrelated keys. A hand edit, an approved agent edit, the CLI and Settings all go through one apply path, so they cannot behave differently.

### What "live" means for each slice-1 flag

- **`authored_prs_auto_tell` on:** from the next authored-PR snapshot, each PR's owner claims it, the relay's reviews, pushes and finished checks are routed to it, and owners are told about PRs that need attention. If `authored_prs` is off, the save applies and says "has no effect while authored_prs = false". **Off:** claims are released; routed notices not yet delivered are taken back; nothing about the lane is kept, as after a restart with the flag off. Notices already delivered stay in their sessions.
- **`perri_review_wake` on:** the review lane and Perri's standing claim exist at once. Wake starts when his GitHub login is known (looked up at once, retried every minute, as at start). Reviews requested before the switch are not told retroactively. **Off:** the lane and claim go, undelivered review notices are taken back, and the lookup stops.
- **`focus_subscriptions` on:** the `[[subscriptions]]` in the file apply at once, the follow starts, and the calendar monitor (if running) watches their series. **Off:** every subscription claim is released, waiting messages are taken back, the follow stops, and the watched series empty.
- **`starting_soon` on** (with Fred enabled): the monitor starts and announces as a freshly started daemon would. With Fred disabled the save applies but says "the calendar monitor stays off: Fred is disabled". **Off:** the monitor stops; the Stand-up tab shows its "not set up" reason; subscription tells already queued from it are taken back.
- **`starting_soon_lead_minutes`:** entries not yet announced use the new lead. An entry that the longer lead now covers is announced at once. Nothing is announced twice.
- **Off then on** does not tell a focus again what it was already told, and does not announce a calendar entry twice (**ambitious bet**: the stored records are dropped when a lane is off today, so this asks the same of a restart).

### Semantics of a live change

- **One save is one change.** Every key that differs from what is in force is applied together or not at all. A change that touches the four slice-1 flags at once ends exactly where a restart with that file would.
- **A half-written file never applies.** A file being written (empty, truncated, over 1 MiB, or not parsing) changes nothing. A change that turns something off or removes something applies only when the file reads the same twice (the subscription rule, for the whole file). Latency budget: a hand edit applies within 10 s of the save; a CLI or Settings change within 2 s.
- **Validate, then apply.** A save with an invalid value for any live key applies nothing from that save. The old values stay, and the refusal names the key and the rule, never the value. Because a restart would instead fall back to the default for that key, the refusal also says so: "Not applied: `starting_soon_lead_minutes` must be 1–120. Still running with 15. At the next restart the default (15) would be used: fix the file." (D7.)
- **A file that would not start the daemon is called out:** "config.toml does not parse (line 42). The daemon keeps running on the last good settings, but it would not start with this file."
- **Every save gets a one-line answer, naming each key:** "Applied: perri_review_wake on." / "Saved. Takes effect after the next daemon restart: tcp_addr." / "Not applied: …". A restart-only key never claims to be live. When a value is under an environment override: "tcp_addr is set by NOSTROMD_TCP_ADDR; the file value has no effect."
- **Idempotent.** Saving the same content again, or a comment-only edit, changes nothing and writes no history entry.
- **Running work is not interrupted.** No session ends, no terminal closes, no task restarts unless it belongs to the key being changed. Sessions are not told that settings changed. They only start or stop receiving notices in the affected lane.
- **Failure half-way.** If a change cannot be completed, what was applied from it is rolled back and the answer is "Not applied". If rollback itself fails, the answer and status list exactly which keys are in force and which are not, and say "restart recommended". The daemon never stays silently half-applied.

### Where he sees it

- **Slice 1:** the daemon log on every host; `nostromo config status` (read-only: each live key's value in force, keys waiting for a restart, the last refusal, overrides; never a secret); `nostromo config history`. On each Mac the app shows the one-line answer as a transient, non-modal notice after any save its daemon read, with **Restart Daemon…** (Update PRD, D8) when a restart-only key is waiting.
- **Slice 2:** `nostromo config set <key> <value>`, `unset`, `undo`, on each host, Tokyo over SSH. `set` shows the before and after and asks for confirmation. It refuses to run without an interactive terminal ("Run this in your own terminal"), so an agent's shell cannot use it. It refuses restart-only trust keys entirely ("`[uplink] egress` is changed by editing config.toml and restarting"). For other restart-only keys it writes the file and says "Saved. Takes effect after the next daemon restart."
- **Slice 3:** **Settings ▸ Daemon**, headed "This Mac's daemon (Sendai)", next to Keyboard and the planned Updates and Appearance sections. It shows slice-1 keys as controls, other keys read-only with their class ("restart-only", "edit config.toml"), status, history and **Undo Last Change**. Subscriptions are listed by name, focus and subject, with the action shown in full, hidden, bidi and control characters made visible (the Run Command sheet's rule). Each can be turned off or removed; none can be created or edited here (D5).

### Audit and undo

- **Every applied change, refusal and pending-restart save is recorded:** local time, host, key, old and new value, surface (file edit, CLI, Settings), outcome. Booleans, numbers and enums are shown in full. Free text (a subscription's action, a model name) is shown as its length and a short fingerprint, never in full. Secrets (`relay_token`) are shown only as set, changed or removed. History is visible in `nostromo config history` and Settings ▸ Daemon, kept 90 days.
- **Undo** reverts the most recent applied change set, through the same path, as its own recorded entry. Pressed again, it walks back one more. It restores free text exactly, even though history never displays it. It refuses when a later change touched the same keys ("`perri_review_wake` changed again at 14:10; undo would overwrite it"). Undo never touches restart-only trust keys.

### Trust

| Who | May change | How |
|---|---|---|
| The operator, by hand | Everything | Edit the file; restart for restart-only keys |
| The operator, CLI (his terminal) | Live and restart-only keys, except trust keys | Confirmed before/after |
| The operator, Settings (Mac, person-only gesture) | Live keys in the UI; tightening of tighten-live keys; turning off or removing a subscription | Gesture-gated; never a loosening |
| An agent | Nothing directly | Edits the file, and he approves each write; or stages a CLI command that he runs and confirms |
| Phones, iPads, satellites, the primary, TCP peers | Nothing | No wire verb exists; each host changes only its own file |

- **Loosening needs more ceremony than tightening.** Tightening (add a PHI repo, drop a publish topic, lower device admin, stop sharing transcripts, turn a lane off, remove a subscription) is live from any operator surface. Loosening is never offered in Settings. Widening what leaves a Mac (`egress`, `[uplink] phi_repos_exempt`, wider topics or admin) and every trust-boundary key (`[qa]`, `mode`, uplink identity, listeners, `[terminal]`) are hand edits followed by a restart. No tool writes them.
- **Settings is person-only.** Synthetic clicks and keys, app-control actions and automation presses do nothing (VoiceOver's own activation counts; the QA instance's existing relaxation applies). App-control's tree gets a fixed placeholder in place of Settings ▸ Daemon's controls and subscription text (PR #632's review showed app-control can type into and read a sheet's text field).
- **No replay or stale write.** A Settings or CLI change is based on the values it showed. If the file changed in between, the write is refused: "config.toml changed since this was shown; review again".
- **A subscription's action is an instruction to an agent.** Its text is created or edited only in the file. An agent that adds or edits one needs his click on that write, and the approval card shows the full `action` text with hidden, bidi and control characters made visible. When such a change applies, every Mac shows the answer naming the subscription and its focus ("Subscription `standup` added for teri"), so a subscription never appears unnoticed. History records its name, focus and the action's length and fingerprint.

### Relation to Update Nostromo and graceful restart

This removes the restarts for every slice-1 key, including every one he was asked to restart for this week. Restarts remain for listeners, identity, trust keys, credential sources and agent enable switches (until a later slice). When a save leaves a restart-only key waiting, the Mac offers **Restart Daemon…** (D8, with its pre-flight and drain). On Tokyo the CLI says that a restart is needed and does not restart anything. A restart never loses a pending change: the restarted daemon reads the same file.

---

## Acceptance criteria: slice 1, live apply from the file

1. With `perri_review_wake = false` running, setting it to `true` in the file makes the review lane and Perri's claim exist within 10 s, with no daemon restart, and every session and terminal still running.
2. The same holds for `authored_prs_auto_tell`, `focus_subscriptions` and `[agents.fred] starting_soon`, each on and then off. Turning one off releases its claims and takes back its undelivered notices.
3. **Restart parity:** for each slice-1 key and each direction, the state seen from outside after the live change (`nostromo config status`, the daemon's diagnostics, its lanes, claims, running monitors and stored notice state) equals the state of a fresh daemon started with the same file, ignoring uptime and timestamps. Pinned by a test that runs both and compares.
4. A save changing four slice-1 flags at once applies all four, or none.
5. A file truncated mid-write, a zero-length file, a file over 1 MiB, and a file that does not parse each change nothing. The last good settings stay in force, and the answer says the file would not start the daemon (for the parse error).
6. A save that only turns something on applies on the first read. A save that turns something off applies only after two identical reads. A one-time half-written read that drops a flag never turns it off.
7. An invalid value for a live key (`starting_soon_lead_minutes = 500`) applies nothing from that save. The old value stays, and the answer names the key, the rule, the value in force and what a restart would use, never the bad value.
8. Changing `starting_soon_lead_minutes` from 15 to 30 announces at once an entry starting in 20 minutes that was not yet announced. No entry is announced twice.
9. With Fred disabled, turning `starting_soon` on applies, starts nothing, and says why.
10. A save changing `tcp_addr` answers "Saved. Takes effect after the next daemon restart: tcp_addr", changes no listener, and status lists it as waiting. Under `NOSTROMD_TCP_ADDR` it says the file value has no effect.
11. Saving identical content, or a comment-only change, writes no history entry and changes nothing.
12. `nostromo config status` and `history` work on Tokyo and on each Mac, print no secret, and show free text only as length and fingerprint.
13. On a Mac, every save the daemon reads shows a one-line notice naming each key and its outcome, and offers Restart Daemon… when a restart-only key is waiting.
14. Turning a lane off then on does not re-tell a focus a notice it already received, and does not re-announce a calendar entry. **Ambitious bet**: today those records are dropped with the lane.
15. An agent's write to the file still needs the operator's click every time, and no session rule is offered for it (unchanged; regression test).
16. A subscription added by any file edit shows the Mac notice naming it and its focus. The approval card for an agent's write that contains an `action` shows hidden, bidi and control characters visibly.

## Acceptance criteria: slice 2, `nostromo config`

17. `nostromo config set perri_review_wake true` at an interactive terminal shows before and after, asks for confirmation, writes the file with comments and other keys unchanged, and the change applies within 2 s.
18. Run without an interactive terminal (an agent's shell), `set`, `unset` and `undo` refuse and change nothing. Staged into his terminal by an agent and run by him, they work, with the same confirmation.
19. `set` refuses `[qa] allow_cross_focus_pane_writes`, `mode`, `[uplink] egress`, `url`, `token_path`, `phi_repos_exempt`, `host_name`, `tcp_addr`, `ws_addr` and `[terminal]` keys, with the message to edit the file and restart. A `set` that widens a tighten-live key is refused the same way.
20. If the file changed between showing before/after and confirming, the write is refused.
21. `undo` reverts the last applied change set, records itself, and walks back one more each time. It refuses when a later change touched the same keys. It restores a subscription's action byte for byte.
22. History is kept 90 days, and older entries are gone.

## Acceptance criteria: slice 3, Settings ▸ Daemon

23. Settings ▸ Daemon names the Mac it controls, shows slice-1 keys as controls and the rest read-only with their class, and a toggle applies within 2 s with the one-line answer.
24. A synthetic click or key, or an app-control action, changes nothing and is reported. App-control's tree shows a placeholder in place of the section's controls and subscription text.
25. Subscriptions show name, focus, subject and the full action with hidden, bidi and control characters visible. Turn off and Remove work. There is no way to create or edit one.
26. No control loosens a tighten-live key or touches a restart-only trust key.
27. Undo Last Change matches criterion 21.

---

## In scope

- Live apply of the slice-1 keys from the file on all three hosts, with validation, answers, status, history and undo.
- `nostromo config status | history | set | unset | undo` on every host.
- Settings ▸ Daemon on each Mac for that Mac's daemon.
- Bringing `[push]` and `[[subscriptions]]` reloads under the same answers and history.

## Out of scope

- An agent tool to propose or make changes (option C).
- Changing another host's settings, a primary pushing config, or syncing files between hosts.
- Phones and iPads viewing or changing daemon settings.
- Making restart-only keys live; restarting the daemon (the Update PRD owns that).
- Editing the approvals engine's rules, device registrations or secrets through any surface.
- Creating or editing a subscription's action outside the file.
- Live `[agents.<name>] enabled`, `authored_prs`, accounts and credentials (a later slice at most, after parity is proven on slice 1).
- App preferences (Keyboard, Appearance), which stay app-side.

## Product risks

- **Config drift.** A live change that leaves the daemon in a state a restart would not produce is worse than a restart, because it shows up days later as "it worked until I rebooted". Criterion 3 is the guard: every live key gets a live-versus-fresh comparison test, and no key joins the live set without one.
- **A refused save hides a broken file.** Live keeps the last good settings while the file on disk would start differently, or not at all. The answer and status must say so every time (criteria 5, 7). A quiet refusal is the worst outcome.
- **An agent changes what agents are told.** A subscription's action is a standing instruction. The click on an agent's file write is the only gate, and he may approve without reading. Hence the visible-characters card, the per-subscription notice, and no subscription editing in any new surface.
- **"Live" becomes assumed.** Once most keys are live, he may expect a restart-only key to have taken effect. Every answer names each key's outcome, and status lists what waits.
- **Loosenings that are already live.** `[push] hosts` and `phi_repos_exempt` loosen without a restart today. This PRD records them and keeps them out of Settings (D4); it does not remove them.
- **Flapping.** Toggling a lane on and off quickly could spam or starve focuses. Criterion 14 and take-back on off are the guard.
- **Tokyo is forgotten.** Without slice 2, the primary's settings stay hand-edited. Slice 2 is cheap and should follow slice 1 closely.
- **Collision with work in flight.** Slice 1 touches the notice engine (`src/mother/notices/`, where Jonesy asked to be told), the calendar monitor, the subscription reloader and daemon start-up. Slice 3 touches the Settings window that the Updates and Appearance sections are also extending.

## Decisions for the operator

My recommendation first, then the main alternative.

1. **Shape.** *Recommend:* A (live apply from file), then D (CLI on every host), then B (Settings ▸ Daemon on Macs). *Alternative:* A then B, with Tokyo staying hand-edited.
2. **Agents (option C).** *Recommend:* never build an agent settings tool. Agents edit the file under his per-write click, or stage a CLI command he runs. *Alternative:* a propose-and-approve sheet showing before/after, which brings back the app-control and identity questions the Update PRD avoided.
3. **Source of truth.** *Recommend:* the file, always. Every surface writes it, and one apply path reads it. *Alternative:* the daemon holds settings and writes the file as a mirror, which allows richer UI but gives two places to disagree.
4. **Loosening.** *Recommend:* loosening only by hand or the CLI, never in Settings. Trust keys and anything widening what leaves a Mac are hand edit plus restart, with no tool. `[push]`'s existing live loosenings stay as they are, now with history. *Alternative:* make every loosening restart-only, including `[push] hosts` and `phi_repos_exempt` (a change to today's `nostromo push host`).
5. **Subscription actions.** *Recommend:* created and edited only in the file. CLI and Settings show them (hidden characters visible) and may turn off or remove. *Alternative:* edit in Settings behind the person-only gate with the visible-characters field.
6. **CLI write guard.** *Recommend:* `set`, `unset` and `undo` need an interactive terminal and a typed confirmation. *Alternative:* allow `--yes` without a terminal, leaving his approval of the agent's Bash command as the only gate.
7. **An invalid value.** *Recommend:* refuse the save and keep the old value, saying what a restart would do (a deliberate, announced exception to parity). *Alternative:* strict parity: apply what a restart would (the default) and warn.
8. **Slice-1 keys.** *Recommend:* the five he restarted for, plus the re-read-only keys (poll intervals, `vip_senders`, `authored_prs_exclude_orgs`, `perri_targeted_relay`, `[agents.huey]`). *Alternative:* only the five.
9. **History and undo.** *Recommend:* 90 days; undo walks back one change set per press and refuses over later changes. *Alternative:* single-level undo, history kept forever.
10. **Feedback for a hand edit on a Mac.** *Recommend:* a transient notice in the app for every save the daemon reads. *Alternative:* only in status and Settings ▸ Daemon, with no notice.
11. **Agent enable switches and `authored_prs`.** *Recommend:* restart-only for now; reconsider after slice 1's parity tests have held for a while. *Alternative:* plan them as slice 4 now.
