---
node_id: standup-report-element
title: A Stand-up tab in the Teri focus that shows the daily stand-up report as a folding tree
grain: goal
status: done
parent_id: null
plan_docs: [".claude/plans/standup-tab-2a-fixup.md"]
created: 2026-12-02
updated: 2026-12-02
---
# PRD: A Stand-up tab in the Teri focus that shows the daily stand-up report as a folding tree

**Author:** Ada
**Status:** Draft for the operator's review, revised for addendum 2 (report structure, Personal work, Jonesy trigger) and for the Teri/Jonesy sessions' contract input (a section depth of 3; the schedule source writes skipped status files; `missed`, pending the operator). Nothing is queued. Archie plans from this after the operator settles "Decisions for the operator".
**Source:** the operator via the Teri focus, 2026-12-02 (brief: `~/.claude/handoffs/standup-report-focus-element-brief.md`, with addendum 1 (a **Stand-up** tab in the Teri tab row) and addendum 2 (settled report structure; trigger on Jonesy); screenshots `~/.claude/standup-reports/2026-12-02-flattened-render.png` and `…-focus-tabs.png`; hand-made sample `~/.claude/standup-reports/2026-12-02.md`). Two contract inputs from the Teri session that builds the generator (structured ticket and PR fields; the generator owns PHI enforcement) are folded in.
**Builds on:** the Teri surface (`TeriSurfaceView`, its five tabs and `WorkDetailView`), the work hub (`src/data/work/`), the peer audience rules (`classify_server_msg` in `src/ipc/peer.rs`, `docs/mcp/panes.md`), Jonesy in Nostromo (`docs/plans/jonesy-in-nostromo.md`).
**Surface:** the Mac app's Teri focus on Kobe. Nothing here reaches a phone, a tablet, a satellite uplink, a push notification or an agent tool in v1.

> Two Nostromo slices, plus the generator built on the Teri side in parallel against the file contract below.
> (1) The contract and a Stand-up tab that renders the latest report. (2) History by date, copy, the
> "new" marker, Send to agent. The trigger (Jonesy notifies the Teri focus) is a separate dependency;
> neither slice waits for it. Criteria marked **ambitious bet** are wanted as written; they are flagged, not softened.

---

## Problem

Every weekday at 10:00 am CT the operator runs "Daily Stand Up: AI Referrals" and reads a summary of his work aloud while the team looks at the Jira board. Today he builds that summary by hand in the Teri chat. The chat transcript renders nested bullets flat: a headline, its ticket line, its cause and its fix all sit at the same indent with the same bullet, so he cannot scan down the headlines or find where one item ends and the next begins. The report also disappears into the transcript; there is no history to look back at.

He wants the report produced automatically before the meeting, kept on disk one per day, and shown in the Teri focus as something he can present from with no setup.

## Audience

The operator, on Kobe (the Carefeed laptop), at about 9:55 am CT on a meeting day, with the Teri focus open and a Teams call on the other screen. He reads one headline per item aloud, top to bottom, and expands an item only when someone asks a follow-up. Outside the meeting he opens older reports occasionally ("what did I say on Monday?") and copies an item or a whole report into Slack or Teams. He uses mouse and keyboard about equally and needs the VoiceOver path to work.

## Today (read from `origin/main` at `59398f70`, 2026-12-02)

- **The Teri surface** is a tab strip above the chat: Picks · Todos · Jira · Sentry · Repo docs. Each tab is a list pane on the left (filter chips, a search field, grouped rows; 40% of the width by default, divider position remembered once for the whole surface) and a detail pane on the right with **Open in…** (⌘O; web links and file reveals, only `http`/`https` are ever launched from work content) and **Send to agent…** (⌘⇧S; a confirmation sheet that starts a new focus or a Mother job, with the item's text fenced as third-party). ⌘1 to ⌘5 select tabs, ⌘R refreshes, ⌘F searches. The selected tab and each tab's selection are remembered across relaunches.
- **Tab labels carry a count or a marker:** "Todos 18", "Jira ◌ Loading", "Picks ○ Coming soon", "Sentry ⊘ Sign in", "◔ Rate-limited", "⚠ Error". These are the tabs' own convention; the sidebar's no-pill rule (`docs/sidebar-badges.md`) is about sidebar rows and does not apply here.
- **Where the data comes from:** the daemon (`nostromd`) owns every source. Repo docs, the closest analogue, watches `.claude/` folders on disk with file-system events (plus a 5-minute safety rescan) and pushes status and snapshots to the Mac. Picks are Teri's own output, persisted by the daemon and shown in a custom list view. A source reports a state (fresh, stale, empty, loading, not configured, error) and the tab and a banner say it plainly.
- **Audience:** every Teri and work frame (`TeriState`, `WorkSnapshot`, `TeriPicks`, `WorkDetail`, …) is classified `Sensitive` and is **never delivered to a network peer**: not a paired phone, not a TCP client, not a satellite's uplink. Kobe is a satellite with the work-egress profile.
- **Events to focuses (Jonesy):** the daemon embeds Jonesy's delivery engine, one hub per host. Sources today are the Mother job feed, the GitHub relay and the `gh` poll. Delivery writes an event into a focus's session as a turn (`SessionManager::inject_notice`: now if idle, queued behind a turn otherwise) on lanes for jobs, PRs, reviews (to the built-in Perri focus, behind `perri_review_wake`) and followed terminals. When the target focus has no running session, nothing starts and no turn runs (the Perri precedent). Jonesy's core reads no wall clock by itself, and there is **no timer, schedule or calendar source** yet; its vision lists them as a later stage. Jonesy runs **inside `nostromd`** as a library, and its sources are written in this repo (the job feed and relay sources are), so a schedule source would run in Kobe's daemon. The daemon already reads the operator's calendar for Fred (`src/data/fred_calendar.rs`).
- **The Teri agent** is a plugin (`~/.claude/plugins/cache/thehammer-teri/teri`) with its state in `~/.teri/`. Report generation belongs to the Teri focus. Nostromo never edits the plugin.

---

## Who owns what

- **Jonesy owns "it's time"** (settled by the operator; designed in a separate brief to Jonesy). As agreed between the Teri and Jonesy sessions: a schedule source on Kobe's plane fires **15 minutes before each non-cancelled instance** of "Daily Stand Up: AI Referrals", read from the calendar (not a fixed 9:45), notifies the Teri focus session, and, if the session does not acknowledge, falls back to a headless `claude -p` run of the same Teri skill. It keeps one durable claim per meeting instance (`standup.begin`) so an instance is begun at most once, and it has a manual fire. **It must honour a Kobe-only constraint**: no other host's daemon (Sendai, Tokyo) ever fires, runs or writes for the stand-up. Jonesy keeps no stand-up status of its own: **the status lives only in the file.**
- **Jonesy's schedule source is in `nostromd`.** Jonesy runs inside the daemon as a library, so the schedule source is daemon code on Kobe. Proposed (peer agreement, pending the operator; Decision 10): on a day with no meeting or a cancelled meeting no agent runs, and the schedule source itself writes the **skipped** status file. That is a narrow daemon write path into the folder, bounded under "Writers" below.
- **The Teri skill owns generation** (in the Teri session or the headless fallback). It gathers, writes `ok` and `failed` files (it is their only writer) and enforces PHI. The report's structure (sections, their names and order) is its content, not Nostromo's.
- **The Stand-up tab owns display only.** It needs nothing from the trigger beyond a file appearing in the folder. It never generates, regenerates, fetches ticket content, calls Jira or GitHub for a report, or writes to the folder. It does not hardcode section names, so the structure can change without a Nostromo release.
- **Which side reads the folder: the daemon on Kobe, as a new Teri source, pushing to the Mac app over the local connection.** This matches how every other tab gets its data, and it puts report frames under the existing `Sensitive` class, so "never to a network peer" holds by construction rather than by a new exception. The consequence to accept: a report is visible only in the Mac app connected to Kobe's own daemon.

### Open dependency: what "Jonesy notifies the Teri focus" needs (for the plan and the operator)

Not part of either tab slice; listed so it is not lost. Checked against `origin/main` (59398f70) and `thehammer/jonesy` (25f0283): none of it exists yet.

1. **A calendar-based schedule source.** Missing. Jonesy has no timer, schedule or calendar source. The daemon's Fred calendar feed is a likely input; whether it can see cancellations reliably is for the plan.
2. **Routing to the built-in Teri focus, with an acknowledgement.** Missing. Lanes exist for jobs, PRs, reviews and terminals; none routes to Teri, and none has an "acknowledged" signal. The review lane's wake of the built-in Perri focus is the precedent.
3. **The headless fallback.** Missing. Today a missing session means nothing happens (the Perri precedent). Starting `claude -p` unattended from the daemon has one precedent, the boxed Picks generator, which is far narrower than a run that reads Jira, GitHub, Mother and the calendar.
4. **The Kobe-only constraint, the durable once-per-instance claim, the manual fire, and the skipped-file writer** (below).
5. **The turn lands in the operator's live Teri chat.** When the session acknowledges, generation runs as a turn in the chat he uses all morning, reading third-party ticket text, with the Teri session's permissions.

Slice 1 of the tab does not depend on any of this: it is built and tested against fixture files, and until the trigger exists the operator can ask Teri in chat to write today's report.

---

## The file contract

Both sides build against this. It is the only interface between them. It does not own scheduling: the trigger appears only as the report's `status`, and the status lives nowhere else.

### Location and naming

- Folder: `~/.claude/standup-reports/` on Kobe.
- Per meeting day: `YYYY-MM-DD.json` (read by the tab) and `YYYY-MM-DD.md` (for humans). The date is the **Central calendar date of the meeting** the report prepares for, never the UTC date.
- The generator writes the `.md` first and the `.json` last, each by writing a dot-prefixed temporary file in the same folder and renaming it into place. A `.json` that exists is therefore complete. Files are written mode `0600`. A status-only file (skipped, failed) needs no `.md`.

### Writers

Exactly two processes may write to the folder, both on Kobe only:

| Writer | May write | Never |
|---|---|---|
| The Teri skill (session or headless fallback) | `ok` and `failed` reports (`.json` and `.md`) | Replace an `ok` file with `failed` for the same day |
| Jonesy's schedule source, inside `nostromd` (proposed, Decision 10) | `skipped` status files only: `YYYY-MM-DD.json` for **today's Central date**, `status: "skipped"`, `reason` one of `no_meeting`, `meeting_cancelled` (and `missed` if Decision 11 adopts it), no `sections`, no `.md` | Write a report, any other file name or date, any other status; overwrite any existing `.json` for that date; follow a symbolic link (the folder or the target); write anywhere outside the folder; write on any host other than Kobe |

The daemon's write uses the same temporary file and mode `0600`, and is placed **only if no file of that name exists** (a no-replace rename, so it can never clobber a report written a moment earlier). Its log line names the date, the status and the reason, nothing else. The Mac app and the tab never write.

**Precedence when both write the same day: `ok` > `failed` > `skipped`.** A writer never replaces a file of higher precedence.

- **A late cancellation after a report was generated:** the schedule source finds a file already there and writes nothing. The tab shows the report. (It cannot know the meeting was cancelled; acceptable, since the report is still true.)
- **A generator run finishing after a skipped file was written** (a manual fire on a cancelled day, or a fallback run that was slow): the generator's `ok` or `failed` replaces the `skipped` file atomically. The tab follows the change live.
- **A failed retry after an `ok` report:** the generator leaves the `ok` file in place.
- The tab considers only regular files whose names match `^\d{4}-\d{2}-\d{2}\.(json|md)$`. Dotfiles, temporary files, other names and subfolders are ignored. Symbolic links are ignored (never followed), and if the folder itself is a symbolic link the tab treats it as not set up. Nothing outside the folder is ever read.

### The `.md` is derived

The JSON is the source of truth. The generator renders the `.md` from the same data (same sections, items and details, nested with real indentation). The tab never parses the `.md`. A date with only a `.md` (such as today's hand-made sample) appears in history as "Markdown only", openable in the editor.

### Shape (version 1): a recursive section tree

`parts` from the first draft is gone: the top-level sections (Carefeed, Personal) are the parts. Sections are one recursive shape with a **depth limit of 3 section levels**, which is exactly Teri's structure: part → section → subsection, with items only in leaves.

- Carefeed → Referrals (RM) → Done or in QA / In progress / Open questions (3 levels).
- Carefeed → Other tickets → the same three (3 levels).
- Carefeed → Work without a ticket, Reviews, Ops and incidents: leaf sections (2 levels). Themes under Work without a ticket can be items flagged `needs_ticket`, or a third level of theme sections; both are valid.
- Personal → one section per repo (2 levels).

No flattened titles ("Referrals: Done"). Fixture F1 is this exact structure.

```json
{
  "schema_version": 1,
  "report_date": "2026-12-02",
  "status": "ok",
  "reason": null,
  "reason_text": null,
  "generated_at": "2026-12-02T09:45:12-06:00",
  "window": { "start": "2026-12-01T10:00:00-06:00", "end": "2026-12-02T10:00:00-06:00",
              "meeting": "Daily Stand Up: AI Referrals" },
  "warnings": [{ "source": "github", "code": "unavailable" }],
  "sections": [
    { "key": "carefeed", "title": "Carefeed", "sections": [
      { "key": "rm", "title": "Referrals (RM)", "sections": [
        { "key": "done", "title": "Done or in QA", "items": [
          { "id": "rm-1221",
            "headline": "Lady of the Oaks: accepted referrals no longer move to Lost when the hospital drops them.",
            "ticket": "RM-1221", "status": "Done",
            "prs": [{ "repo": "Carefeed/referral-monitor", "number": 911 }],
            "details": [
              { "label": "cause", "text": "The monitor closed a referral after a single missed listing." },
              { "label": "fix", "text": "Merged:", "children": [ "Close only after repeated absence (#911)." ] }
            ] } ] } ] },
      { "key": "no-ticket", "title": "Work without a ticket", "sections": [
        { "key": "aidin-partner-api", "title": "Aidin Partner API", "flags": ["needs_ticket"], "items": [
          { "id": "aidin-1", "headline": "The Aidin Partner API series is half merged." } ] } ] },
      { "key": "reviews", "title": "Reviews", "summary": "Reviewed 14 PRs from 6 people", "items": [
          { "id": "rev-6573", "headline": "Requested changes on the deploy lock-wait fix.",
            "flags": ["changes_requested"], "prs": [{ "repo": "Carefeed/admin-portal", "number": 6573 }] } ] }
    ] },
    { "key": "personal", "title": "Personal", "sections": [
      { "key": "thehammer/nostromo", "title": "thehammer/nostromo", "items": [
          { "id": "nostromo-620", "headline": "Authored PRs now show a Conflicts badge.",
            "prs": [{ "repo": "thehammer/nostromo", "number": 620 }] } ] } ] }
  ]
}
```

| Field | Rule |
|---|---|
| `schema_version` | Integer. The tab renders version 1. A higher version is shown as "Made by a newer generator; update Nostromo" and not rendered. Unknown fields at a known version are ignored. |
| `report_date` | `YYYY-MM-DD`; must equal the file name's date, else the file is malformed. |
| `status` | `ok`, `skipped` or `failed`. Anything else is malformed. |
| `reason` | Expected for `skipped` and `failed`, null for `ok`. Closed set. Skipped: `no_meeting`, `meeting_cancelled` (written by the schedule source), `missed` (if Decision 11 adopts it; schedule source), `manual` (Teri skill). Failed: `calendar_unavailable`, `source_unavailable`, `timeout`, `budget_exceeded`, `phi_check_failed`, `internal`. A missing or unknown code displays as "Skipped" or "Failed" with no reason; it does not make the file malformed. |
| `reason_text` | Optional, at most 200 characters, shown under the reason. |
| `generated_at`, `window.start`, `window.end` | RFC 3339 with an explicit offset. `window` is required for `ok`, optional otherwise. `window.start` is the start of the previous non-cancelled meeting; `window.end` is the start of the meeting this report prepares for, so it is normally **15 minutes later than `generated_at` by design**. That is never shown as an error or as lateness; the only lateness shown is `generated_at` at or after `window.end` ("generated after the meeting started"). `generated_at` is required on every file. |
| `warnings` | Optional, for an `ok` report that is missing a source. `source` from `calendar`, `jira`, `github`, `mother`; `code` from `unavailable`, `partial`. Unknown values are shown generically ("A source could not be read"). |
| `sections` (top level and nested) | A section is `{key?, title, summary?, flags?, sections? or items?}`: it holds **either** subsections **or** items, not both (both is malformed). At most **3 section levels** (Carefeed → Referrals → Done); a fourth is malformed. At most 80 sections in the file. Order in the file is the order shown. Required for `ok` (it may be empty: the tab then says "Nothing to report in this window"). On a `skipped` or `failed` file, `sections` is ignored if present. |
| section `key` | Optional, at most 100 characters, unique among its siblings. Used to remember collapse state across days (the key path, e.g. `personal`). |
| section `title` | Required, 1 to 120 characters, one line. |
| section `summary` | Optional one line, at most 200 characters, shown on the section's own row and visible in the default fold (Reviews: "Reviewed 14 PRs from 6 people"). |
| Empty sections | The generator omits them (Ops and incidents when nothing happened, an empty state under Other tickets). The tab also hides any section with no items anywhere below it **and** no summary, so a stray empty one never shows. |
| item | Minimum: `id` and `headline`. Everything else is optional; an item with no ticket (work without a ticket, a review, a personal PR) is fully valid. Reviews and Personal items carry only `prs` (for example `{repo: "thehammer/nostromo", number: 620}`) and validate. |
| item `id` | Unique within the report, at most 64 characters. Keeps an item's expansion across a rewrite of the same day's file. A duplicate id makes the file malformed. |
| item `headline` | Required, 1 to 280 characters, one line. The read-aloud sentence about the work's purpose or outcome, not its number. |
| item `ticket`, `related_tickets` | Optional primary key and up to 20 related keys, each matching `^[A-Z][A-Z0-9]{1,9}-[1-9][0-9]{0,6}$` (any Jira project: RM, CORE, INT, PAYM, APP, …). A key that does not match is dropped (no link, no error). Ticket keys do not apply to Personal items. |
| item `status` | Optional, at most 40 characters (the Jira status name). |
| item `prs` | Up to 20 entries of `{repo, number}`: `repo` is any `owner/name` (each part `[A-Za-z0-9_.-]{1,100}`, not `.` or `..`), so Carefeed and personal repos alike; `number` a positive integer. Invalid entries are dropped. |
| `flags` (section or item) | Optional, closed set: `needs_ticket`, `changes_requested`, `multi_pr_series`, `security_sensitive`, `phi_sensitive_change`, `touches_my_ticket`. Shown as short text tags ("Needs a ticket", "Changes requested", "Series", "Security", "PHI-sensitive change", "Your ticket"). An unknown flag is ignored. A flag names a property of the change, never PHI itself. |
| item `details` | 0 to 60 nodes in total per item, at most 4 levels below the item. A node is a string, or `{label?, text, children?}`. `text` at most 1,000 characters. `label` from `cause`, `fix`, `evidence`, `next`, `decision`, `question`, `note`; an unknown label renders as plain text. |
| Whole file | At most 512 KiB and at most 200 items. Larger: the day shows as "Too large to show" and the `.md` is offered instead. |

**Text is plain text.** No markdown, HTML or URLs are interpreted in any string: `**x**` shows as typed. Control characters and bidirectional-override characters are removed; line breaks inside a headline, title or summary become spaces. Nothing in a report loads anything remote.

**Links come only from structured fields.** A ticket key links to the Jira site the Jira tab already uses (the daemon's configured Jira site); a PR links to `https://github.com/<repo>/pull/<number>`, for Carefeed and personal repos alike. URLs that appear in text are never made clickable. If the Jira site is not configured, ticket keys show without a link.

**A skipped or failed run is a file, not an absence.** A status-only file is `schema_version`, `report_date`, `status`, `reason`, optional `reason_text`, `generated_at`, optional `window`, and nothing else; the tab treats it as fully valid (not malformed, not "unknown"). The schedule source writes skipped files; the Teri skill writes failed files (and `manual` skips). Absence means nothing was recorded for that day: a weekend, a day the Mac was off from before the trigger until after the day ended, a trigger not yet built.

**Malformed** means: not valid JSON, missing a required field (`schema_version`, `report_date`, `status`, `generated_at`; for `ok` also `window` and `sections`; for an item `id` and `headline`; for a section `title`), a wrong type, `report_date` not matching the file name, a duplicate item id, an unknown `status`, a section with both `sections` and `items`, or a fourth section level. A malformed day is shown as "This report could not be read" with a short reason code, never partially rendered, and the `.md` is offered through Open in….

### The generator's obligations (Teri side; recorded here, enforced there)

1. **PHI: ids only.** The Teri focus alone enforces this before it writes, for every section including Personal: no patient names or initials, contact details or credentials copied from ticket descriptions, comments or PRs. Facility and organisation names and ticket and PR ids are allowed, as in the sample's headlines. If its own check fails it writes `failed` / `phi_check_failed` rather than a report.
2. **Read-only:** no Jira transitions or comments, no GitHub writes, no Mother changes.
3. Times in the file carry their real offset (CST `-06:00`, CDT `-05:00`); it does not rely on `calendar.sh`'s fixed UTC-5.
4. It writes a `failed` file when a run it starts does not produce a report, follows the precedence rule above, omits empty sections, lists an item that belongs to a ticket once (under its ticket, not again under Ops), and rewrites the same day's files atomically if run again.

The tab does **not** treat the file as trusted because of these obligations, whichever writer produced it. It is a file on disk: the size and depth bounds, malformed and unknown-version handling, plain-text rendering with no remote loads, and the audience rule all apply regardless.

---

## The experience

### The tab

A sixth tab, **Stand-up**, at the end of the Teri tab row (⌘6). Its label follows the tabs' convention:

| Situation (Central date) | Label |
|---|---|
| Today's report is `ok` | `Stand-up 23`: the number of items in the whole report (every section, Personal included; reviews counted only in a summary are not items). A small dot follows it until the operator first opens today's report (slice 2). |
| Today's run was skipped | `Stand-up ○ Skipped` |
| Today's run failed, or today's file is malformed or too large | `Stand-up ⚠ Failed` |
| No file for today yet (before the trigger, weekend, trigger not built) | `Stand-up ○ None today` |
| Folder missing, or a symbolic link | `Stand-up ○ Not set up` |
| Daemon has not reported yet | `Stand-up ◌ Loading` |

Nothing is added to the Teri row in the sidebar: no bar, no dot. A new report is not something that blocks or waits on him.

### Layout: the left pane is the report tree (recommended)

The tab keeps the surface's list-and-detail layout.

**Left pane, top line:** the report's date and window, "Wed 12-02 · Tue 12-01 10:00 am CT → Wed 12-02 10:00 am CT · generated 9:45 am CT", then the date control (slice 2), **Expand all** and **Collapse all**. A report generated after its meeting started says so: "generated 10:31 am CT, after the meeting started". Warnings show under it in one line ("GitHub could not be read; PRs may be missing.").

**Left pane, tree.** Each section level has its own header style and indent, so Carefeed, Referrals (RM) and Done or in QA are told apart at a glance. A section header shows its title, its item count ("Done or in QA · 5", counting every item below it), its summary if any ("Reviews · Reviewed 14 PRs from 6 people") and its flags ("Aidin Partner API · Needs a ticket"). Under the deepest headers, one row per item shows the full headline, wrapped onto as many lines as it needs, **never truncated**, one headline per row, with the item's flags as short tags after it.

**Default fold:** every section and subsection title (with summary and flags) and every item headline are visible; item details are hidden. Each item has a disclosure control; expanding it shows the ticket key and status on the first line ("RM-1221 · Done"; an item with no ticket shows its PRs instead, "nostromo#620"), then the details with real indentation, one level per nesting step, labels as a bold prefix ("Cause:", "Fix:", "Decision:"). `decision` and `question` details are visually distinct so open asks are easy to spot. Any section can be collapsed (hiding everything below it), and a collapsed section keeps its header, count, summary and flags.

**Right pane:** the selected item: headline, flags, ticket and status, related tickets, PRs, the full details tree expanded, and the two existing buttons. **Open in…** lists "Open RM-1221 in Jira" (the primary, ⌘O, or the first PR when there is no ticket), each related ticket, each PR ("Open referral-monitor#911", "Open nostromo#620"), and "Open the Markdown file". **Send to agent…** (slice 2) opens the existing sheet with the item's headline, ticket, status and details as the third-party text; destinations and rules are unchanged. Selecting a section header shows its title, summary, flags and item count.

**Read-aloud size:** headlines render at least at the size of the surface's row titles, and ⌘+ / ⌘− scale the report text in this tab (remembered). The operator can read down every headline without clicking anything.

**Remembered state:** item expansion is remembered per item id for that day's report and resets for a new day. A section the operator collapses stays collapsed in later reports, by its key path (collapse Personal once and it stays collapsed at stand-up), until he expands it.

### States

- **Skipped:** the tree is replaced by a plain line, "No report today: the stand-up meeting was cancelled." (or "there is no stand-up meeting today.", or for `missed`, "the Mac was asleep until after the meeting started."), and a button to the last good report.
- **Ok but empty** (`sections` is empty): "Nothing to report in this window." with the top line as usual.
- **Failed:** "Today's report failed: the calendar could not be read." plus `reason_text` if any, the generated time, and a button to the last good report.
- **None today:** the latest report is shown, with a one-line banner above the tree: "No report for today yet. Showing Tue 12-01."
- **Malformed / too large / newer version:** the plain explanation, "Open the Markdown file" if the `.md` exists, and the last good report one click away.
- **Not set up:** "Stand-up reports appear here when Teri writes them to ~/.claude/standup-reports."

### Live update

The tab follows the folder while the app runs (whether or not the tab is showing). When today's `.json` appears or is rewritten:

- If the tab is showing the latest report, it switches to the new one in place within 2 seconds, keeping the expansion of items whose id is unchanged and the operator's collapsed sections.
- If the operator is looking at an older date, he stays there and a banner offers "Today's report is ready. Show".
- The tab label updates whether or not the tab is visible.

### History (slice 2)

A date control on the top line: a pop-up of every date that has a file, newest first (at most the latest 365), each marked "Skipped", "Failed", "Markdown only" or with its item count. Days with no file are not listed. ⌘[ and ⌘] step to the previous and next listed date; "Latest" returns to the newest. The tab opens on the latest date each time it is shown unless he picked an older one in this window.

### Copy (slice 2)

⌘C, and a context menu on rows: **Copy Item**, **Copy Section**, **Copy Report**. Copied text is plain text with `- ` bullets and two spaces per nesting level, which renders nested in Slack and Teams. A section header copies as its title (with " · summary" when it has one) and its flags in brackets ("[Needs a ticket]"), and everything below it nests under it. An item copies as its headline (with its flags in brackets), then "RM-1221 · Done" or its PRs, then its details. A report copies with its window line first. Copy Section on Carefeed copies nothing from Personal. Copy never includes anything not in the report.

### Keyboard and VoiceOver (required)

- ⌘6 selects the tab and puts the keyboard in the tree. ↑/↓ move through section headers at every level, items, and detail rows when expanded. → or ⌘→ expands, ← or ⌘← collapses; ← on an already collapsed row, or on a detail row, moves to its parent. ⌥⌘→ expands all, ⌥⌘← collapses all (back to the default fold: sections open, details hidden). ⌘O and ⌘⇧S act on the selected item. ⌘C copies the selected item or section.
- VoiceOver reads a section as "Referrals (RM), section, level 2, 7 items, expanded" (plus its summary and flags: "Reviews, section, level 2, Reviewed 14 PRs from 6 people, 2 items"), an item as "<headline>, needs a ticket, RM-1221, Done, collapsed", and a detail as "Cause: <text>, level 2". The banners, the state lines and the top line are readable. Expand all and Collapse all are buttons with labels.

---

## Privacy and audience

- Report content stays on Kobe in v1, **including the Personal section**: it gets exactly the same treatment as Carefeed content (`Sensitive`, never to a network peer), even though personal repos are not work data. It never reaches a paired phone or tablet, a TCP client, a satellite uplink to Tokyo, a push notification, the Picks session or any MCP tool. The phone's view of the Teri focus (hosted focuses and chat) shows no Stand-up content.
- Later, sending a report to a device would need: an operator decision that report headlines may leave Kobe, a per-host audience rule for work-egress hosts that allows it, and a review of what the generator's PHI guarantee covers. None of that is in v1.
- The daemon's logs name a report only by its date, status, reason code, size and an error class. No title, summary, headline, detail, ticket key, repo or PR number is ever logged.
- The tab never fetches ticket content or calls Jira or GitHub on behalf of a report. It renders only the file. Links open in the browser only when the operator clicks them.
- The daemon's only write into the folder is the schedule source's skipped status file (if Decision 10 stands), within the bounds under "Writers". It carries no report content.

---

## Fixtures (published with the contract; both sides test against them)

| # | Fixture | Exercises |
|---|---|---|
| F1 | Teri's exact structure: Carefeed → Referrals (RM) → three states, Carefeed → Other tickets → two states (one omitted), Carefeed → Work without a ticket (leaf; one item flagged `needs_ticket`), Carefeed → Reviews (leaf; summary plus two notable items with flags and only `prs`), Carefeed → Ops and incidents (leaf); Personal → two repo sections whose items carry only `prs` (`thehammer/nostromo`). `generated_at` 9:45, `window.end` 10:00 | Tree at depth 3, counts, summary, flags, default fold, ticket-less items, links to Carefeed and personal repos, no lateness marker |
| F1b | F1 with Work without a ticket split into theme subsections (depth 3), one flagged `needs_ticket` | Section-level flag |
| F2 | Carefeed only, no Ops section, no Personal | Omitted sections |
| F3 | Items with only `id` and `headline` | Minimum item |
| F4 | A section with no items below it and no summary; a Reviews section with a summary and no items | Hidden empty section; summary-only section shown |
| F5 | Status-only files exactly as the schedule source writes them: `skipped` / `no_meeting`; `skipped` / `meeting_cancelled`; `skipped` / `missed` (if Decision 11 adopts it); a `skipped` file with no `reason`; a `skipped` file that also carries `sections` | Skipped states; status-only files are valid; `sections` ignored |
| F6 | `failed` / `calendar_unavailable` with `reason_text`; `failed` with an unknown reason code | Failed states |
| F7 | `ok` with warnings (github unavailable; an unknown source) | Warnings line |
| F8 | Malformed: invalid JSON; missing headline; date mismatch; duplicate item id; unknown status; a section with both `sections` and `items`; four section levels; `ok` with no `window`; no `generated_at` | Malformed handling |
| F9 | `schema_version: 2`; a version 1 file with unknown fields, an unknown label and an unknown flag | Version rules |
| F10 | Over 512 KiB; 201 items | Size bounds |
| F11 | Spring DST (2027-03-15) and fall DST (2027-11-08) windows | Central times |
| F12 | Invalid `ticket`, `related_tickets`, `repo` (`../x`) and PR `number` (0) | Dropped structured fields |
| F13 | Markup and a URL in headline, summary and detail text; control and bidi characters | Plain text |
| F14 | A `.md`-only day; a symlinked `.json`; `.2026-12-02.json.tmp`; `notes.json` | Folder rules |
| F15 | `generated_at` after `window.end`; `generated_at` exactly equal to `window.end` | "after the meeting started" |
| F16 | `ok` with an empty `sections` array | "Nothing to report" |
| W1–W6 | Writer cases for the schedule source (folder states, not files): no file for today; an `ok` file already present; a `failed` file present; a `skipped` file present; the folder a symbolic link; a symbolic link named for today's `.json` | The skipped-file writer's bounds and precedence |

## Acceptance criteria: slice 1, the contract and the latest report

1. The Teri tab row shows a sixth tab, "Stand-up", after Repo docs; ⌘6 selects it; ⌘1 to ⌘5 are unchanged.
2. With F1 dated today (Central), the label reads `Stand-up N` where N is the number of items in the file across every section, Personal included.
3. Opening the tab on F1 shows every section and subsection title at every level, the Reviews summary, the `needs_ticket` flag on its theme, and every item headline, and no detail text.
4. Each section header shows the count of all items below it; Carefeed's count equals the sum of its subsections'.
5. With F2, no Ops and incidents or Personal header appears. With F4, the empty section does not appear and the summary-only Reviews section does, with its summary.
6. A 280-character headline is shown in full (wrapped, not truncated) at the default list width.
7. Expanding an item shows "<ticket> · <status>" (or its PRs when it has no ticket) and its details; a detail three levels deep is indented three steps further than the item. Collapsing hides them again.
8. Collapsing a section hides everything below it and keeps its header, count, summary and flags. Expand all shows every detail; Collapse all returns to the default fold. ⌥⌘→ and ⌥⌘← do the same.
9. F3's items render with headline only, no ticket line, no links, and no error.
10. The top line shows the window start and end and the generated time in Central, from the file's offsets, regardless of the Mac's time zone setting. F1 (generated 15 minutes before `window.end`) shows no warning, error or lateness marker; both F15 cases show "after the meeting started".
11. **DST (F11):** a window `2027-03-12T10:00:00-06:00` → `2027-03-15T10:00:00-05:00` shows "Fri 3-12 10:00 am CT → Mon 3-15 10:00 am CT"; a window `2027-11-05T10:00:00-05:00` → `2027-11-08T10:00:00-06:00` shows "Fri 11-5 10:00 am CT → Mon 11-8 10:00 am CT".
12. A file named for 2026-12-03 with a generated time of `2026-12-03T03:45:00Z` (9:45 pm CT on 12-02) is filed under 12-03 by its name, and "today" is decided by the Central date.
13. Each F5 file for today: label `Stand-up ○ Skipped`; the tab says why ("Skipped" alone with no reason), offers the last good report, renders nothing from a `sections` array, and never shows "could not be read". F16 shows "Nothing to report in this window."
14. F6 for today: label `Stand-up ⚠ Failed`; the tab says the run failed and why (or "Failed" alone for the unknown code), and offers the last good report.
15. No file for today and an `ok` file for yesterday: label `Stand-up ○ None today`; the tab shows yesterday's report under a "No report for today yet" banner.
16. Each F8 case shows "This report could not be read" with a reason code, renders none of its items, and offers the `.md` when it exists.
17. F9: version 2 shows "Made by a newer generator; update Nostromo" and renders nothing; the version 1 file with unknowns renders, with the unknown label as plain text and the unknown flag not shown.
18. F10 is shown as "Too large to show" and not rendered.
19. A ticket `RM-1221` opens `<configured Jira site>/browse/RM-1221`, a ticket `CORE-88` opens `<configured Jira site>/browse/CORE-88`; a PR `{Carefeed/referral-monitor, 911}` opens `https://github.com/Carefeed/referral-monitor/pull/911` and `{thehammer/nostromo, 620}` opens `https://github.com/thehammer/nostromo/pull/620`. F12's invalid values produce no link and do not hide the item. A URL written inside text is not clickable.
20. F13's markup is shown exactly as typed, with nothing loaded; control and bidi characters are removed.
21. F14: the symlinked `.json`, the temp file and `notes.json` are ignored; a symbolic-link folder shows `Stand-up ○ Not set up`.
22. With the tab showing the latest report, writing today's `.json` (temp file + rename) updates the tree within 2 seconds, keeps items with unchanged ids expanded and collapsed sections collapsed. With the tab not showing, the label updates within 2 seconds.
23. With the folder missing, the label reads `Stand-up ○ Not set up`; creating the folder with a valid file brings the report in without relaunching.
24. A section collapsed by key path (`personal`) is collapsed when the next day's report opens.
25. A paired-device or satellite-uplink connection receives no frame carrying report content (titles, summaries, headlines, details, ticket keys, repos, PR numbers), from Carefeed or Personal, in any state above.
26. Daemon logs produced while reading every fixture contain none of those either.
27. VoiceOver reads a section (with level, count, summary and flags) and an item (with flags, ticket and state) as specified, and the keyboard alone can select the tab, move through every level, expand and collapse an item, a section and all, and open the selected item's ticket or PR.

## Acceptance criteria: the skipped-status writer (with the trigger work, if Decision 10 stands)

Not a tab slice; listed here so the daemon's new write path is pinned wherever it is built.

W-a. On Kobe, for a no-meeting day (W1), the schedule source creates today's `.json`: `schema_version` 1, today's Central `report_date`, `status: "skipped"`, `reason: "no_meeting"`, a `generated_at`, mode `0600`, no `.md`; the tab shows it as F5 does.
W-b. With an `ok`, `failed` or `skipped` file already present for today (W2–W4), the schedule source writes nothing and the file's bytes are unchanged.
W-c. With the folder a symbolic link (W5) or a symbolic link at today's `.json` (W6), it writes nothing and follows nothing.
W-d. It never writes a date other than today's Central date, a status other than `skipped`, a reason outside its set, `sections`, a `.md`, or any file outside the folder.
W-e. On a daemon not configured as the stand-up host (Sendai, Tokyo), it writes nothing and fires nothing.
W-f. A generator `ok` written after a `skipped` file replaces it, and the tab updates live; a generator `failed` written after an `ok` file does not replace it.
W-g. Its log lines carry only the date, status and reason.

## Acceptance criteria: slice 2, history, copy, marker, send

28. The date control lists every date with a `.json` or `.md` file, newest first, marked with item count, "Skipped", "Failed" or "Markdown only"; dates with no file are absent.
29. ⌘[ and ⌘] step between listed dates; "Latest" returns to the newest.
30. While viewing an older date, a new file for today produces a "Today's report is ready" banner and does not change what is shown until he chooses Show.
31. Copy Item produces the headline (with flags in brackets), then "<ticket> · <status>" or its PRs, then details as `- ` bullets with two spaces per level. Copy Section on Reviews starts "Reviews · Reviewed 14 PRs from 6 people"; Copy Section on Carefeed contains every Carefeed subsection nested and nothing from Personal; Copy Report starts with the window line.
32. After today's `ok` report first appears, the label shows a dot after the count until the tab shows today's report once; the dot does not return for a rewrite of the same day.
33. Send to agent… on an item opens the existing sheet with the item's headline, ticket, status and details as the read-only third-party text; nothing is sent until he confirms.
34. ⌘+ and ⌘− change the size of report text in this tab, and the size is the same after a relaunch.
35. **Ambitious bet:** from the app already open on another tab, the operator gets to today's report showing every headline with one keystroke (⌘6) and nothing else, every time, including the first time after a relaunch. It matters because the whole point is presenting with zero setup while a call is live.

## Suggested slicing

1. **Contract, fixtures and latest report** (criteria 1 to 27). The contract text and F1 to F16 are published first so the Teri side and the schedule source can test their writers against the same fixtures.
2. **History, copy, marker, Send to agent, text size** (28 to 35).
3. **Teri side, in parallel and not Nostromo work:** the generation skill, writing files that pass the fixtures' validation; until the trigger exists, on request in chat.
4. **The trigger** (the open dependency above, with W-a to W-g): Jonesy and Nostromo work, planned separately. Neither tab slice waits for it.

## In scope

- The Stand-up tab, its label, both slices' behaviour, the file contract and its fixtures.
- Following the folder on Kobe and the states for missing, malformed, oversized, newer-version, skipped and failed files.

## Out of scope

- Generation: its prompt, data gathering, retention, PHI checks and the report's section names and order (Teri side).
- The trigger: Jonesy's calendar-based schedule source, its delivery to the Teri focus, the acknowledgement and the headless fallback (named above as a dependency, not designed here). Only the skipped-file writer's bounds (W-a to W-g) are specified, because they touch this contract.
- A "Generate now" button or any way for the tab to start generation (see Decisions).
- Showing reports on iPhone or iPad, or on any Mac not connected to Kobe's daemon.
- An MCP tool that exposes reports to agents. The Teri agent can read its own files.
- Editing a report in the tab, or writing anything back to the folder.
- Auto-switching to the Stand-up tab at meeting time.
- Search and filters in the tab.

## Product risks

- **A wrong headline is read aloud as fact.** The tab presents with authority whatever the generator wrote. The tab helps by showing the generated time and any missing-source warning on the top line, where he sees it before reading.
- **A PHI slip is displayed on a shared screen.** He presents to the team over Teams. The generator owns enforcement; the tab cannot detect a name. The v1 audience rule keeps a slip from spreading to devices, but not from the meeting screen.
- **Personal work on a work screen share.** The report now includes Personal, and the default fold shows its headlines. Collapse-by-key-path lets him hide it once; he still needs to remember to do so the first time.
- **No report and no explanation.** The schedule source records no-meeting and cancelled days (and missed ones, if adopted), but a trigger not yet built, a daemon not running, or a fallback run that dies without writing `failed` still leave no file, which the tab can only show as "None today".
- **Generation in the live Teri chat.** When the session acknowledges, the operator's morning chat gets a long unattended turn reading ticket text just before the meeting. When it does not, a headless run reads the same text with no one watching. Both are costs of the settled trigger design, raised for the plan.
- **A second writer in the daemon.** The daemon gains a write path into a folder in `~/.claude/`. The bounds under "Writers" keep it to one file name, one status and no overwrite; a bug there could still hide a report behind a skipped file only if the no-replace rule were broken, which W-b pins.
- **Contract drift.** Two sides building separately can disagree on edge cases; the shared fixtures are the guard, and the unknown-version rule keeps a newer generator from being half-rendered.
- **Headline length versus pane width.** A long headline in a 40% pane wraps to three lines, and the deeper tree uses more indent. The operator can drag the divider, but that position is shared with the other tabs.

## Decisions for the operator

Settled by addendum 2 and removed from this list: the report structure (now a section tree, depth 3, in the contract) and the scheduling owner (Jonesy triggers, the Teri skill generates).

1. **Layout.** Recommended: the left pane is the folding tree and the right pane shows the selected item with Open in… and Send to agent…, matching the other tabs. Alternative: one full-width foldable view with no detail pane, actions in a context menu; wider headlines and less indent pressure for a three-level tree, but it breaks the tabs' pattern.
2. **Where the tab sits.** Recommended: last, ⌘6, so ⌘1 to ⌘5 keep their meaning. Alternative: first (⌘1), at the cost of retraining every other shortcut.
3. **What the tab label counts.** Recommended: every item in the report, Personal included (one simple number that matches what is on screen). Alternative: Carefeed items only, the part he presents at a Carefeed meeting.
4. **Personal at stand-up.** Recommended: the default fold shows Personal like any other section, and a collapse is remembered by key path, so he hides it once. Alternative: Personal starts collapsed in every report until expanded, so it never appears on the work screen share by accident.
5. **Detail structure.** Recommended: free nesting with an optional label from a small closed set (cause, fix, evidence, next, decision, question, note), so decisions and questions stand out. Alternative: plain strings and `{text, children}` only, as the brief proposed.
6. **Text format.** Recommended: plain text only, links only from `ticket`, `related_tickets` and `prs`. Alternative: a tiny inline subset (bold, code); more for both sides to get right, and nothing in the sample needs it.
7. **A morning with no report** (trigger not built, daemon down, a run that died). Recommended: no "Generate now" in the tab; the tab says "None today" (or "Skipped" / "Failed") and shows the last report, and he uses the trigger's manual fire (or, until the trigger exists, asks Teri in chat); the file then appears live. Alternative: a button in the tab that invokes the manual fire; one click closer, but the tab would start Teri-side work and depend on the trigger existing.
8. **"New report" marker.** Recommended: a dot in the tab label until first viewed, nothing in the sidebar. Alternative: the count alone; or an amber waiting bar on the Teri sidebar row, which would treat a report as something waiting on him.
9. **Send to agent target.** Recommended: the existing sheet unchanged (new focus or Mother job). Alternative: "Ask Teri about this", which posts the item into the Teri focus's own chat; closer to how he works with Teri, but a new path for third-party text into a live chat.
10. **The schedule source writes skipped files** (agreed between the Teri and Jonesy sessions, not yet by the operator). Recommended: adopt it, within the "Writers" bounds (Kobe only, today's date only, `skipped` with its reason set only, never overwriting, no symlinks, temp + rename, `0600`): on no-meeting and cancelled days no agent runs, yet the tab can still say why there is no report, and the status lives in one place (the file). Alternative: the daemon never writes to the folder; the schedule source wakes the Teri skill even on those days just to write the skipped file, which costs an agent run per skip and leaves the day blank whenever that run does not happen.
11. **A missed run** (Kobe asleep until after the meeting started). Recommended: record it, as `skipped` / `missed`, written by the schedule source when it wakes past the instance's start with no file for today; a report generated after the meeting is rarely worth reading, and the operator can still use the manual fire, whose `ok` replaces the `missed` file. Alternative: generate late on wake, so there is always a report for the record, shown as "generated after the meeting started".

## Addendum: operator's decisions as relayed by the Teri session (2026-12-02)

Relayed by the Teri session, not typed to the coordinator directly; to be confirmed when the operator reviews this PRD with the plans. Where the text above disagrees, this addendum wins.

1. **Trigger:** a Fred calendar event 15 minutes before the meeting (arrives 9:45 am CT), via Jonesy. **No headless fallback and no Mother job:** if the run is missed he does it live. Remove the headless `claude -p` fallback from "who owns what" and from the dependency list.
2. **Missed runs:** recorded as `skipped` with reason `missed`, written on wake. `missed` is in the skipped reason set. A manual run's report replaces it (decision 11 as recommended).
3. **Declined and cancelled instances are both skipped** (no report). Add a reason for a declined instance if `meeting_cancelled` does not cover it (proposed: `meeting_declined`).
4. **Windows are adjacent.** A report's `window.start` is the previous report's `window.end`, where "previous" is the last `ok` report on disk, so nothing falls between reports. A window can therefore span several meetings (after skipped, missed or failed days). Nothing in the contract or the tab may assume `window.start` is the previous meeting's start, or that a window is about 24 hours: the tab shows the window as given, and a multi-day window is normal, not a warning. Fixtures need a window spanning a weekend and one spanning several skipped days.
5. **The skipped-file writer's bounds and the precedence rule (ok > failed > skipped) are accepted** (decision 10 as recommended).
6. **"The PRD is approved; proceed to the plan."** Decisions 1–9 are taken as recommended unless he says otherwise at review.

## UNRESOLVED (2026-12-02): two relayed versions of the skipped/missed design conflict

The addendum above (via the Teri session) says the daemon's schedule source writes `skipped` files (`no_meeting`, `meeting_cancelled`/declined, `missed` on wake) within the Writers bounds, with ok > failed > skipped precedence.

The Jonesy session then reported that the operator settled the opposite with it: **the daemon writes NO stand-up status files and has no stand-up-specific tool.** The trigger is generic: Fred's calendar check becomes an event-plane source announcing any upcoming calendar entry 15 minutes ahead, knowing nothing about consumers; the Teri focus subscribes to the one series with its own action. Consequences: (1) no skipped-file writer in Nostromo; the Writers section, its bounds and precedence rules, criteria W-a to W-g and fixtures W1–W6 fall away, "Nostromo never writes to the folder" stands unamended, and the generator is the only writer; (2) the TAB works out "no meeting", "cancelled or declined" and "missed" itself, from the calendar the daemon already reads plus the absence of a report file for that instance; (3) there is no `standup.begin`; once-per-instance is the generator's own never-overwrite rule.

Both were relayed by peer sessions. The coordinator has asked the operator directly which holds. Until he answers: the file-rendering core (contract for `ok`/`failed` files, the tree, folding, links, audience, bounds) is common to both and can be planned; how a day WITHOUT an ok/failed report is labelled (from skipped files, or derived from the calendar) is the open part and must be a separable piece of the plan.
