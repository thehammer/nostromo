---
node_id: run-a-command-and-click-to-run
title: "Run a command from a modal, and click to run commands an agent offers"
grain: goal
status: in-progress
parent_id: null
plan_docs: [".claude/plans/command-offer-card-click-feedback-fixup.md", ".claude/plans/command-offer-card-click-feedback.md", ".claude/plans/flaky-mac-command-offer-tests.md", ".claude/plans/run-command-1-fixup.md", ".claude/plans/run-command-1-modal-mac-fixup.md", ".claude/plans/run-command-2-click-to-run-mac-fixup.md", ".claude/plans/run-command-2-click-to-run-mac-followups-fixup.md", ".claude/plans/run-command-2-click-to-run-mac-followups.md", ".claude/plans/run-command-2-offers-fixup.md", ".claude/plans/run-command-3-links-fixup.md", ".claude/plans/run-command-sheet-ax-press.md"]
created: 2026-12-02
updated: 2026-12-02
---
# PRD: Run a command from a modal, and click to run commands an agent offers

**Author:** Ada
**Status:** Draft 2026-12-02. Three operator decisions recorded (see "Decided"). The product calls I made are under "Decisions for the operator". Archie plans from this once those are confirmed.
**Source:** `.claude/features/backlog/2026-12-02-run-a-command-from-a-modal-and-click-to-run-commands-an-agent-offers.md`
**Builds on:** `docs/terminal.md` (Command staging: text rules, the person-only gate, privacy), `docs/mcp/panes.md` (who receives what an agent wrote), `docs/app-control.md`, `docs/prds/device-chat-and-perri-review.md` (what a device may do).
**Surface:** the Mac app, only for a focus whose session runs on this Mac. Nothing here reaches a phone, a tablet, a TCP peer or a satellite.

> Three slices, shipped in order: (1) the Run Command modal and result card;
> (2) agent-offered commands with Shift+click and Ctrl+click; (3) clickable
> links. Slice 3 is independent of the other two. Criteria marked
> **ambitious bet** are wanted as written; they are flagged, not softened.

---

## Problem

The operator often needs one short command's result: `git log -3`, `swift test --filter X`, `aws sso login`, a five-line loop. Today that costs a terminal: ⌘T, type or paste, read, close the pane. When the agent suggests the command, it costs more: select the code block, copy, ⌘T, paste, check nothing was lost, Enter, close.

Most of those commands are ones the operator would run anyway, in the focus's own directory, on his own Mac. The agent already knows which command it wants him to run, but the operator has no way to run it with a single deliberate gesture, and nothing tells him which code blocks are offered for running and which are just quoted.

## Audience

The operator alone, at his Mac, in a focus where an agent is working. Typical moments: mid-triage, when the agent says "run this to confirm"; after a merge, to pull and rebuild; when a session needs something only the human can do (an SSO login that opens a browser, a command the session's approval rules forbid it). Several times an hour on a busy day. Never on the phone, never in a remote or production shell.

## Decided (operator, 2026-12-02; not re-opened)

1. **The agent does not see the output** of a command run this way. (First version; may change later.)
2. **A modifier guards accidental clicks.** Shift+click opens the modal pre-filled with the command. Ctrl+click runs it straight away. A plain click runs nothing. Copy stays.
3. **Local only, permanently.** Never a remote or production shell, never from the phone or any paired device. This matches the standing rule that remote and production commands are typed by hand, and the MCP terminals rule ("never send commands to a remote shell by any mechanism").

## The trust change, stated plainly

Today the rule is "the agent stages, only the human presses Enter". Slice 2 is a deliberate, narrow exception: **one human gesture runs agent-written text, on this Mac, in this focus's directory.** It is bounded by what follows:

- **Only offered commands can be run.** An agent offers a command by calling a tool. The offer appears as a command card in that session's conversation, at the point where the call was made. Code blocks in response prose, quoted pages, file contents and tool output never get a run control, whatever they contain. A quoted "runnable" marker is therefore just text.
- **What runs is byte-for-byte what was shown.** An offer cannot be edited after it is made. A changed command is a new offer, and the old card says "Replaced".
- **The person-only gate.** Run gestures count only if a person made them, under the same rule that places a staged command today: no synthetic click or key, no app-control action, no Accessibility press from automation. VoiceOver's own activation counts. The only exception is the QA instance that already relaxes this gate.
- **Threat model.**
  - *Prompt injection through quoted content.* A page or file tells the agent to offer `curl … | sh`. Mitigations: the card always shows the full command, the directory and who offered it; Ctrl+click works only on a command that is visible in full; the offer text rules refuse hidden characters; Shift+click is always available for review.
  - *A session offering a command in another focus.* See "Caller identity" below.
  - *A command that changes between display and run.* Offers are immutable, and the run uses the text from the moment of the click.
  - *Content hidden in the text.* Invisible, bidi and control characters, unusual spaces, long space runs and over-long commands are refused when the agent offers them, never just rendered.
  - *An agent flooding offers.* Offers are rate-limited per focus.
  - *An agent pressing its own button.* The person-only gate stops this.
- **Audit.** Every offer, refusal, run, cancel and finish is recorded with: focus, offering session (agent name), gesture (`modal`, `shift_review`, `ctrl_run`), exit status, duration, byte counts and a SHA-256 of the command text. The command text and the output are never recorded (see "Decisions for the operator", D4).

### Caller identity (open bug, 2026-12-01)

A session can claim another focus's identity (`.claude/bugs/open/2026-12-01-mcp-caller-identity-is-self-declared-…`). **Slice 2 does not have to wait for that fix, provided this minimum rule holds:** an offer can be run only in the focus whose conversation shows the offering tool call. The card names that focus and its working directory, and the command runs there. If an offer claims to be from a focus other than the conversation it appears in, it gets no run control (copy only), and the mismatch is audited. If that rule cannot be guaranteed while the bug is open, slice 2 waits for the fix. Slice 1 and slice 3 do not depend on it.

---

## Slice 1: Run Command modal

### The experience

**Terminal > Run Command…** (⌥⌘T, see D1) opens a sheet on the key window's focus. The sheet shows:

- the focus name and the working directory, which is the same one ⌘T would open in;
- a multi-line monospaced editor, focused;
- a fixed line: "Runs without a terminal: no input, no prompts. Stops after 30 minutes."
- **Run** (⌘Return) and **Cancel** (Escape).

**While it runs**, the sheet shows output as it arrives (stdout and stderr together, in order), a running timer and **Stop**. Closing the sheet does not stop the run.

**Afterwards**, a **result card** appears in the focus's conversation, at the time the run started. It is marked as the operator's own run, and the session never receives it. Collapsed, it shows one line: the first line of the command, the exit status (`exit 0`, `exit 2`, `stopped`, `timed out`, `could not start`) and the duration. Expanded, it shows the full command, the directory, the start time, the source ("You" or "Offered by <agent> in <focus>"), and the output, with **Copy command** and **Copy output**. While a run is in progress the card says "Running" and has Stop.

**Environment.** The command runs the way a new ⌘T terminal's shell would: the operator's login shell and environment, in the focus's working directory. It does not get the agent session's environment, which holds Nostromo's own session variables. It has no terminal and its input is empty, so a command that reads input gets end-of-input at once. A command that needs a terminal fails the way it would without one, and the card shows that failure.

**Limits.** Stop sends an interrupt, then ends the command for good if it has not exited after 5 seconds. The card says `stopped`. After 30 minutes the run is stopped the same way, and the card says `timed out`. The card keeps at most 2,000 lines or 256 KiB of output: the head and the tail, with "N lines omitted" between them. At most 3 runs can be in progress per focus. A fourth is refused with "3 commands are already running in this focus".

**Not offered.** The menu item is disabled when the app is not connected and for a focus whose session runs on another Mac.

### Acceptance criteria: slice 1

1. Terminal > Run Command… and ⌥⌘T open the sheet for the key window's focus, showing that focus's name and the directory ⌘T would use (the daemon's home directory for a focus without one).
2. The editor accepts multi-line text. Run executes all of it as one script, in that directory, and creates no terminal pane.
3. `pwd` prints the focus's working directory. `echo $NOSTROMO_PTY_ID` prints an empty line. A variable that is set in the operator's login shell and missing from the session's environment is present.
4. `read x; echo "got:$x"` finishes at once and prints `got:`.
5. Output appears in the open sheet within 1 s of being printed. Closing the sheet leaves the run going, and the card shows "Running".
6. A finished run leaves one result card, showing the command, directory, exit status, duration and output. `false` shows `exit 1`.
7. Stop on `sleep 600` ends it within 6 s, and the card says `stopped`. A command that ignores the interrupt is also ended within 6 s.
8. A run still going at 30 minutes is ended and shows `timed out`. A test may shorten this limit.
9. A command printing 100,000 lines leaves a card with the first and last lines and an "N lines omitted" count. The app stays responsive.
10. A fourth run in progress in one focus is refused with the message above. Nothing starts.
11. A command that opens a production or remote shell (anything the production-shell guard matches) is refused in the sheet with: "Remote and production shells open only from Terminal > New Remote Shell." Nothing starts.
12. Run, the menu item and ⌥⌘T do nothing for a synthetic key or click (outside the QA instance), and the refusal is reported.
13. The session in the focus receives nothing about the run: no message, no notice, no exit status.
14. Run Command is disabled for a focus hosted on another Mac and when the app is disconnected.

---

## Slice 2: Click to run a command an agent offered

### The experience

The agent calls the offer tool with a command (one or more lines) and an optional one-line note. That call appears in the conversation as a **command card**: the full command in monospace, the note, "Offered by <agent> · runs in <directory>", a copy icon, and a run icon beside it. The run icon's tooltip reads "Shift+click to review · Ctrl+click to run now".

- **Plain click** on the run icon does nothing except show that tooltip. A plain click on the copy icon copies, as it does today.
- **Shift+click** opens the Run Command sheet pre-filled with the command, labelled "Offered by <agent> in <focus>". The operator can read it, edit it if he wants, and press Run. An edited command runs as his own, and the card records that it was edited.
- **Ctrl+click** runs the command at once in the focus's directory. The card switches to "Running" with Stop, then becomes the result card from slice 1, showing "Offered by <agent>". **Ctrl+click is only available when the whole command is visible in the card**: at most 6 lines, nothing collapsed, no line wrapped beyond the card's width limit. For a longer command the run icon offers only Shift+click, and its tooltip says why.
- Running an offered command again is allowed. Each Ctrl+click is one run. A double-click is one gesture, not two.

**Offer text rules.** When the agent offers a command, it is refused unless it passes at least today's staging text rules (`docs/terminal.md`, "Text rules"): no control characters other than newline; no invisible or bidi characters; no unusual spaces or long space runs; nothing that looks like a secret or an SSN or date of birth; nothing that opens a production or remote shell; nothing that types into another terminal. On top of those: at most 40 lines and 4,000 characters, and no leading or trailing blank lines. The agent gets a refusal code; the operator sees nothing.

**When an offer can no longer run**, the run icon is replaced by a short label, and copy still works:

- "Expired: session ended" (the offering session ended or restarted);
- "Expired" (12 hours have passed, or the daemon restarted);
- "Replaced" (the agent offered a changed version);
- "Not runnable here" (the identity mismatch above, or the focus is hosted on another Mac).

**What the agent gets.** It gets confirmation that the offer was made, or a refusal code: `invalid_text`, `too_long`, `looks_like_secret`, `remote_shell_command`, `types_into_another_terminal`, `rate_limited` with `retry_after`, `offers_disabled`, `no_operator`. It is told nothing about whether, when or how a command ran (Decided 1; see D3).

**The operator's switch.** "Let Agents Offer Commands to Run" sits next to the staging switches in the Terminal menu, and is on by default. When it is off, offers are refused with `offers_disabled` and existing cards keep only copy.

**Rate limits.** At most 30 offers per focus per hour, and at most 20 live (runnable) offers per focus. Past either limit, the offer is refused `rate_limited`.

**Keyboard and VoiceOver.** A command card can take keyboard focus (Tab). With it focused, Return or Space opens the review sheet (the Shift+click equivalent), ⌃Return runs at once (the Ctrl+click equivalent, under the same visible-in-full rule) and ⌘C copies. VoiceOver reads the card as "Command offered by <agent>, runs in <directory>: <command>". Its default action is "Review and run", and "Run now" is a separate custom action. The default action never runs anything. A right-click or two-finger click opens a menu with Copy and Review and Run…, and no "Run now".

**Instructions.** The agent must learn from the MCP instructions that the offer tool exists and when to use it. That means a command the user should run locally, now, in this focus's directory, usually one the agent cannot or should not run itself. Never remote or production; no secrets; the agent will not see the result. **Budget:** today the instructions without a kind part peak at 3,323 of `MAX_INSTRUCTIONS_CHARS` (3,350), which leaves 27 characters. With the Claudia part they reach 3,620 of 3,700, which leaves 80. Any useful line is about 180 to 200 characters, so Archie must either raise both ceilings (to 3,550 and 3,900 would fit) or free that space elsewhere in BASE. Draft wording, with the tool name left to Archie: `- <offer tool>: offer a local command (runs in this focus's dir) the user can run with one click; you never see the result. Not for remote/production, secrets, or what you can run yourself.`

### Acceptance criteria: slice 2

15. An offered command appears as a command card in the offering session's conversation, showing the full command, the note, the agent's name, the directory, a copy icon and a run icon.
16. A fenced code block in response prose, including one that copies any marker syntax exactly, has a copy icon and no run icon. So does a code block inside quoted tool output.
17. A plain click on the run icon runs nothing and opens nothing.
18. Shift+click opens the Run Command sheet with exactly the offered text and the "Offered by" label. Nothing runs until Run.
19. Ctrl+click on a command of 6 lines or fewer, shown in full, runs it once in the focus's directory. The result card's command text is byte-identical to the offer.
20. A command over 6 lines, or one the card cannot show in full, has no Ctrl+click: Ctrl+click and ⌃Return do nothing except show why, and Shift+click still works.
21. Ctrl+click, Shift+click and ⌃Return do nothing for a synthetic event or an app-control action (outside the QA instance), and the refusal is reported. An agent driving app-control against its own card cannot start a run.
22. A run gesture within 1 s of the card first appearing does nothing (it guards against a click landing on a card that has just rendered under the pointer). A double-click starts at most one run.
23. Each of these offers is refused with the code shown, and no card appears:
    - text containing U+202E, a zero-width space, a tab, or a run of 5 or more spaces (`invalid_text`);
    - 41 lines, or 4,001 characters (`too_long`);
    - a string the terminal redactor would redact (`looks_like_secret`);
    - an `aws ecs execute-command` or `aws ssm start-session` line (`remote_shell_command`);
    - `tmux send-keys …` (`types_into_another_terminal`).
24. The 31st offer from a focus within an hour, and an offer made while 20 are live, are refused `rate_limited` with a `retry_after`.
25. After the offering session ends, after a daemon restart, and 12 hours after the offer, the card shows the matching expired label, its run gestures do nothing, and copy still works. A replaced offer's card says "Replaced".
26. An offer whose claimed focus differs from the conversation showing it gets "Not runnable here" and copy only, and the mismatch is audited. (This holds until the caller-identity fix lands, and after.)
27. With "Let Agents Offer Commands to Run" off, offers return `offers_disabled`, and existing cards lose their run control.
28. With the Nostromo app not connected, offers return `no_operator`.
29. The offering session receives no message, notice or tool result about a run, its exit status or its output.
30. Keyboard: with a card focused, Return opens review, ⌃Return runs (under criterion 20), and ⌘C copies. VoiceOver exposes "Review and run" as the default action and "Run now" as a custom action.
31. The MCP instructions name the offer tool, and the existing budget tests pass at whatever ceilings Archie sets.

---

## Slice 3: Open links and email addresses from a response

### The experience

In an agent's response prose and in the operator's own messages, `https://`, `http://` and `mailto:` links are clickable. So are bare `https://…`/`http://…` URLs and bare email addresses (opened as `mailto:`). A **plain click** opens the link in the default browser or mail program. A `mailto:` link only opens a draft; nothing is sent. Every other scheme (`file:`, `javascript:`, `ssh:`, `vscode:`, app-specific schemes and so on) renders as plain text and never opens.

Hovering a link shows its real target, with the host emphasised. Hosts that mix scripts are shown in their `xn--` form.

**Visible text versus target.** When a Markdown link's visible text looks like a URL or email address and names a different host (or address) than its target, a click does not open it. Instead a sheet shows "The link text says <text> but opens <target>", with Open and Cancel, and Cancel is the default.

**Untrusted content.** Links inside tool output and tool results (fetched pages, file reads, terminal output) are not clickable. They keep copy where copy exists today. In prose, the mismatch rule above is the guard.

Keyboard: links are reachable with Tab, Return opens them, and VoiceOver reads them as links with their target.

### Acceptance criteria: slice 3

32. A plain click on `https://example.com/x` in response prose opens it in the default browser. A plain click on `ops@example.com` opens a mail draft addressed to it.
33. `file:///etc/passwd`, `javascript:alert(1)`, `ssh://host` and `vscode://…` in prose render as text, and clicking them does nothing.
34. `[https://github.com/x](https://evil.example/x)` opens the mismatch sheet. Cancel opens nothing, and Open opens `https://evil.example/x`.
35. `[the PR](https://github.com/o/r/pull/1)` (text that is not a URL) opens directly, and hovering shows the target.
36. A URL inside a tool result block is not clickable.
37. A link opened from a synthetic click (outside the QA instance) does nothing.
38. Links can be reached and opened with Tab and Return, and VoiceOver announces them as links.

---

## Privacy and audience (all slices)

- **Result cards and run output are local to this Mac's app.** They never reach the session or any agent, a paired phone or tablet, a TCP peer, a satellite's uplink, the activity feed, a daemon log, the audit trail (except as counts and the hash) or a crash report. **Ambitious bet:** like staging, there should be a test-backed proof that no byte of run output reaches any of those paths, not just a convention.
- **Command cards are part of the conversation.** On any surface other than this Mac's app (the phone's read-only conversation, a hosted view on another Mac), the offered command follows the existing transcript audience rules: sensitive focus, PHI-scoped repo, work-egress host and author stamp, per `docs/mcp/panes.md`. Where it is shown at all, it is plain text with no run or review control.
- **App-control and screenshots** see one fixed placeholder ("command output hidden from app-control") in place of a result card's output, as they do for staged commands today. The QA instance still reads it.
- **Persistence.** Result cards are kept in memory only, at most 20 per focus. They are gone after an app quit or daemon restart (see D2).

## Out of scope

- Remote shells, production shells and ECS: permanently (Decided 3).
- The phone, the tablet, and any paired device or satellite starting a run: permanently.
- The agent reading a run's output or exit status (Decided 1; may be revisited).
- Running a command in an existing terminal, or offering "open this in a terminal" from a card. Copy plus ⌘T covers this.
- Interactive commands: a terminal, input, password prompts (`sudo` will fail).
- Offers that choose their own working directory. An agent that needs another directory writes a visible `cd … &&` into the command.
- Making links clickable on iOS, and any scheme beyond the three above.
- Saving or pinning commands, run history beyond the in-memory cards, and scheduled runs.

## Product risks

- **Ctrl+click is the macOS secondary click.** Elsewhere, Control-click opens a context menu, and today's staged-command rows treat it as "do nothing". On a command card it becomes the most powerful gesture. Ctrl+left-click must run, and a true right-click or two-finger click must open the menu, with no confusion between the two. A user who habitually Control-clicks for menus will run things. Mitigations: the visible-in-full rule, the 1 s guard, and no "Run now" in the menu. This is noted, not re-opened.
- **Habituation.** If agents offer commands often, Ctrl+click becomes reflexive, and an injected command gets one gesture. The instructions must keep offers rare and purposeful, and the rate limits bound floods.
- **A false sense of safety.** The text rules catch hidden content, not harmful intent: `rm -rf ~/x` passes. The card must never suggest that an offered command has been vetted.
- **Secrets in output.** The output of `aws configure export-credentials` sits in a result card. That is acceptable only because the card never leaves this Mac's app (see above).

## Decisions for the operator

Each one has my recommendation. Confirm or overturn them in one pass.

- **D1. Shortcut and menu.** Recommend ⌥⌘T, as Terminal > Run Command…, which is free in the app today.
- **D2. Result card persistence.** Recommend memory only, the last 20 per focus, lost on quit or daemon restart. Output can hold secrets, and the terminal store already avoids writing anything like it.
- **D3. What the agent learns.** Recommend nothing at all, not even "the user ran it". You paste back what matters. The alternative, telling it "ran, exit N", is a small first step towards revisiting Decided 1.
- **D4. Audit content.** Recommend counts, exit status, duration, gesture, focus, agent and a SHA-256 of the command, never the text. This matches the terminal audit's "no command, keystroke or output text". The cost is that the audit proves *a* command ran, and only the hash shows *which*.
- **D5. Expiry.** Recommend: the offering session ends, the daemon restarts, or 12 hours pass, whichever comes first. Copy always survives.
- **D6. The Ctrl+click visible-in-full limit.** Recommend 6 lines. Longer commands need Shift+click review.
- **D7. Run limits.** Recommend a 30-minute stop, 3 runs in progress per focus, and 2,000 lines or 256 KiB kept per card.
- **D8. Links.** Recommend plain click (not a modifier) for `https`, `http` and `mailto`, the mismatch sheet for deceptive link text, and no clickable links inside tool output.
- **D9. Caller identity.** Recommend shipping slice 2 before the caller-identity fix, under the "only in the conversation that shows the call" rule. If Archie cannot guarantee that rule, slice 2 waits for the fix.


## Addendum: operator's decisions (2026-12-02)

All of D1–D9 are confirmed as recommended, with two changes. Where the text above disagrees with this addendum, the addendum wins.

- **D1, the shortcut for Run Command…: ⌥⌘R**, if it is free (no main-menu item uses "r" today; Archie verifies against the menu and the system). If it cannot be used, ⌥⌘T.
- **"Run straight away" is ⌘+click, not Ctrl+click.** Control+click stays what it is on macOS (the secondary click; the context menu, which never contains "Run now"). Shift+click still opens the modal pre-filled; a plain click runs nothing. Everything said above about Ctrl+click (the 6-line / shown-in-full limit of D6, the one-second guard after a card appears, the keyboard and VoiceOver equivalents) applies to ⌘+click unchanged. The Ctrl+click product risk is thereby removed; check instead that ⌘+click does not collide with any existing ⌘+click behaviour on transcript text or links (slice 3 opens links on a plain click; say what ⌘+click on a link does, e.g. nothing special).
- **D9 stands:** slice 2 may ship before the caller-identity fix under the "runs only in the focus whose conversation shows the offering tool call" rule. The operator has also asked for that fix to be planned now (separate plan), so if it lands first, slice 2 should build on it.
