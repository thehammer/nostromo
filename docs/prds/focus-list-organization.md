---
node_id: focus-list-organization
title: "Organise the Mac sidebar's focus list: by repo or by project, with drag to reorder"
grain: goal
status: framing
parent_id: null
plan_docs: [".claude/plans/focus-list-index.md"]
created: 2026-12-02
updated: 2026-12-02
---
# PRD: Organise the Mac sidebar's focus list: by repo or by project, with drag to reorder

**Author:** Ada
**Status:** Decisions confirmed by the operator 2026-12-02 ("those decisions all look great"): every recommendation under "Decisions for the operator" stands as written. He added one requirement, "Jump to the next focus that needs you", below. Ready for Archie.
**Source:** the operator, 2026-12-02: "I'd like to be able to reorganize the focus list, and maybe we have a couple of canned ordering mechanisms, like grouping by repo, a project that I define, etc. Would be nice to be able to move focuses around within their sections too, with a grab/drag mechanism."
**Builds on:** `docs/prds/sidebar-appearance.md` (the column, the panel, the list's keyboard path), `docs/sidebar-badges.md` (row design: fixed leading bars, single-line rows), PR #614 (open: the activity mark becomes a fourth bar).
**Surface:** the Mac app's focus list, on each Mac separately. Nothing here reaches a phone, a tablet, a satellite or an agent.

> Three slices, shipped in order: (1) drag to reorder within today's layout;
> (2) projects; (3) collapsible sections. Criteria marked **ambitious bet**
> are wanted as written; they are flagged, not softened.

---

## Problem

The order of the focus list is computed, and the operator cannot change it. Rows are sorted by rules he never chose: repos alphabetically, then focuses within a repo by agent name and then by an internal id, which is effectively random. Two Cody focuses in the same repo sit in whichever order their ids fall, and a focus he returns to twenty times a day can sit below one he has not touched in a week.

The only grouping is by org and repo. His work does not always follow repos: one piece of work can span a repo and its library (Nostromo and Hudson), and one repo can hold unrelated pieces of work. He has no way to say "these four focuses belong together".

## Audience

The operator, at his desk, switching focus many times an hour from a list of fifteen to thirty rows on each Mac (Tokyo primary; Sendai and Kobe satellites each run their own focuses and their own app). He organises occasionally, perhaps a few times a week when work starts or ends, and reads the result constantly. He chose fixed bar positions and one-line rows this week so the list stays dense and nothing moves on its own. He uses mouse and keyboard about equally.

## Today (read from `main` at `59398f70`, 2026-12-02)

The list is built from the Mac's own focuses (`buildNavRows`, `macOS/Nostromo/UI/SidenavGrouping.swift`). The phone has a port of the same rules (`buildFocusRows`, NostromoKit).

1. **Org sections**, each under an uppercase header (28 pt): Carefeed first, Personal second, any others alphabetically. A focus's org is chosen when it is created. A no-codebase focus is always Personal.
2. **Within an org, built-ins first** in a fixed order: Fred, Mother, Perri, Teri (Carefeed); Huey (Personal). They are 40 pt rows with a detail line.
3. **Then focuses with no repo** (no-codebase and other pathless focuses), sorted by agent name.
4. **Then repo groups, alphabetically by repo name.** A repo with one focus is a single row named "Cody in Admin Portal" with no header. A repo with two or more focuses gets a repo header (32 pt) and its rows are indented 12 pt and named by agent ("Cody").
5. **Within a repo group:** by agent name, then by the focus's internal id.
6. **Nothing reorders on state.** Bars, the activity mark and the attention dot are applied in place; a row never moves because something needs the operator.

There is **no parent/child relationship between focuses.** The indentation people read as "child focuses" is the repo group's indent. This PRD does not add one.

The list's keyboard path (PR #619): ⌘; puts the keyboard in the list, ↑/↓ move a highlight over focus rows (headers skipped), Return switches, Esc returns. Every key with ⌘, ⌥ or ⌃ held is swallowed today. Order and grouping are not saved anywhere, because they are always computed.

---

## The experience

### Two modes

**View ▸ Organize Sidebar ▸ By Repo / By Project** (a radio pair). The same two choices appear when the operator clicks the "Focuses" title in the panel header. There are no default shortcuts. The mode is one setting for the whole app on that Mac.

**By Repo** (the default, and what every Mac shows after the update) is today's layout with every order made the operator's:

- Org sections and built-ins stay as they are today: the same headers, the same built-in order, built-ins not draggable.
- Repo groups keep their headers and indentation. On first launch after the update they appear in today's alphabetical order, and focuses within a group in today's order, so nothing visibly moves until he drags something.
- He can drag a focus up or down within its repo group, and the no-repo focuses within their block.
- He can drag a **repo group** (by its header, or a one-focus repo by its row) up or down among the repo groups of its org. The group moves as a whole.
- A focus cannot be dragged into another repo or another org. A drop there is refused: the row returns to where it was.

**By Project** groups focuses under projects the operator names:

- **A project is a named section** he creates. Each focus is in at most one project. Focuses in no project sit in a final section, **No Project**, which is shown only when it has rows.
- **Built-ins** form a fixed block at the top, in the canonical order (Fred, Mother, Perri, Teri, Huey), with no header. They cannot be dragged or put in a project.
- **Org headers are not shown.** The projects are the top level. Inside a project the rows are flat (no repo sub-headers), and a row without a user label uses the full default name, "Cody in Nostromo", because no repo header supplies the repo.
- **Projects are in his order.** He drags a project header to move the whole project. A new project is added at the bottom, above No Project.
- **Dragging a focus into another project assigns it** to that project at the drop point. Dropping it on a project header puts it last in that project. Dropping it into No Project takes it out of its project.
- **Repo claims.** A project can claim repos (project header menu ▸ **New Focuses From ▸** a checklist of the repos this Mac's focuses use). A focus created or resumed in a claimed repo starts in that project. A repo can be claimed by at most one project, and checking it in a second project moves the claim. A claim never moves a focus that already exists.
- With no projects defined, By Project shows the built-ins and then one flat No Project list in his order: a plain manual list with no extra mode.

**Managing projects:**

- A row's context menu gains **Move to Project ▸** with every project (the current one checked), **No Project**, and **New Project…**. New Project… asks for a name and moves the focus into the new project. These items work in both modes. In By Repo, the effect shows when he switches.
- A project header's context menu: **Rename…**, **New Focuses From ▸**, **Move Up**, **Move Down**, **Delete Project…**. Deleting a project with focuses in it asks first ("Its 4 focuses move to No Project. No focus is closed."). An empty project is deleted without asking.
- Project names follow the focus label rules: one line, at most 60 characters, no control or invisible characters, not blank. Two projects cannot share a name (case-insensitive).
- An empty project still shows its header in By Project, so there is somewhere to drop.

### Section headers

- **No header is taller than a focus row's 28 pt, apart from today's repo header, which is unchanged.** Project headers are one line, 28 pt, in the repo header's font and colour.
- **No counts, no pills, nothing on the trailing side** (the row rule from `docs/sidebar-badges.md`). VoiceOver reads a header as "Nostromo, project, 4 focuses".
- Headers are not keyboard stops for ↑/↓ (as today) and never take the keyboard from a pane.

### Collapsing (slice 3)

- Every section header (org, repo group, project, No Project) has a disclosure chevron. Clicking it, or clicking the header, collapses the section to its header alone. The built-in block has no header and cannot collapse.
- **A collapsed header carries its members' bars in the same three fixed slots:** blue if the active focus is inside, red if any member is blocked, amber if any member is waiting, with the same contrast as on rows. Without this, collapsing would hide a blocked agent, which is the risk the sidebar PRD already calls out for the collapsed column. (PR #614's activity bar is aggregated the same way if it has landed.)
- Collapsed rows are skipped by ↑/↓. Switching to a focus inside a collapsed section by any other path (History, a notification, a deep link) expands that section.
- Collapsed state is remembered per section, for the whole app on that Mac.

### Dragging

- **A drag starts after the pointer moves about 4 pt with the button down** on a row or header. A click without that movement selects the focus, as today. A drag never switches focus, never opens or closes the unpinned panel, and never takes the keyboard from the pane that has it.
- **While dragging**, the row follows the pointer and a 2 pt insertion line shows where it will land. Where the drop is refused, no line shows. Near the top or bottom of the list, the list scrolls.
- **Esc during a drag cancels it** (the Esc goes to the drag, not to the terminal). Releasing outside the list also cancels. Either way nothing changes.
- **One row or one section at a time.** No multi-select.
- **No undo command.** Every move is reversed by moving it back. Deleting a project, the only change that loses information, asks first.
- The unpinned glass panel stays open for the whole drag.

### Keyboard and VoiceOver

- With the list holding the keyboard (⌘;), **⌥⌘↑ / ⌥⌘↓ move the highlighted focus** one place within its section, and the highlight goes with it. At a section edge, in By Project, the next press moves it into the adjacent project: ⌥⌘↓ to the top of the next project (or into No Project), ⌥⌘↑ to the end of the previous one. In By Repo it stops. Moving a whole section is in the header's context menu (Move Up / Move Down), not on a key.
- **⇧⌘M** with a row highlighted opens its Move to Project menu at the row (keyboard-navigable as any menu). This is a new key the list must accept; today it swallows every ⌘ key.
- Each move is announced: "Moved to 3 of 5 in Nostromo".
- VoiceOver offers custom actions on each draggable row: **Move Up**, **Move Down**, **Move to Project…**. Section headers offer **Move Up**, **Move Down**, and **Collapse** or **Expand**.

### Attention never reorders

No mode sorts by attention, activity or recency, and nothing moves when a focus becomes blocked, waiting or active. The bars do the signalling, in fixed places on rows that stay where he put them. That is the same principle as the fixed bar slots, carried to row order. A "needs you first" view is out of scope; if he later wants one, it would be a separate, explicitly temporary view, not a mode that reshuffles his order.

### New, closed and resumed focuses

- **A new focus** goes last in its repo group (By Repo) and last in its claiming project, or last in No Project (By Project). A new repo group goes last among its org's repo groups. A focus that becomes active is scrolled into view.
- **A removed focus is forgotten:** its place and its project go with it.
- **A focus resumed from History is a new focus** and is placed as new. A claim brings it back to the right project; its old position is not restored.
- A focus keeps its place and project across renames, app relaunch, daemon restart and its session being rebuilt.

### Persistence and scope

- **Per Mac, kept by the app.** Mode, order, projects, claims and collapsed sections are this Mac's app preferences. They survive app and daemon restarts. They do not go to the daemon, so they never reach a phone, a tablet, a satellite or a peer, and Tokyo's projects do not appear on Sendai. This fits how things are today: each Mac's list holds only that Mac's focuses.
- **One organisation per Mac, in every window.** Unlike open and pinned (which are per display), the list's order and mode are the same on every display. A drag in one window shows in every other window at once.
- **No agent can read or change it.** No MCP tool or daemon verb exposes order, projects or claims, so an agent cannot promote itself or move a focus. Project names do appear in the accessibility tree, so app-control can read them as text, like row labels. That is accepted, as `docs/sidebar-badges.md` accepts it for the marks.
- **If project names ever travel** (a later iOS slice), they are user-authored text and take the label rules of #569: secret redaction, one line, length cap, and none to work satellites, unauthenticated peers or for sensitive focuses.

### The collapsed column

The 36 pt column shows nothing beyond its toggle (`sidebar-appearance.md`). Organisation does not change that.

---

## Acceptance criteria: slice 1, drag to reorder in By Repo

1. After the update, with no saved organisation, the list shows the same rows in the same order as before, and no new header or control appears in it.
2. Dragging a focus within its repo group to a new place moves it there. The order is unchanged after app relaunch, after daemon restart, and after the focus is renamed.
3. Dragging a repo group's header moves the whole group among its org's repo groups. A one-focus repo row moves the same way. Both persist as in 2.
4. Dropping a focus into another repo group or org changes nothing: the row is back in its place, and no insertion line showed there.
5. Built-in rows cannot be dragged, and nothing can be dropped above or between them.
6. A mouse-down with less than 4 pt of movement selects the focus, exactly as a click does today. After a drag, the active focus and the pane holding the keyboard are unchanged: typing goes where it went before.
7. Esc during a drag cancels it, nothing changes, and the terminal that held the keyboard receives no Esc. Releasing outside the list cancels too.
8. Dragging near the bottom of a list longer than the window scrolls it, and a drop at the end lands there.
9. With the unpinned panel open, a drag that ends anywhere leaves the panel open and changes nothing beneath it.
10. A new focus appears last in its repo group. A focus in a new repo appears last among its org's repo groups.
11. A removed focus, recreated in the same repo, appears last (not in its old place).
12. A drag in one window shows in every other main window without a click.
13. A focus becoming blocked, waiting, active or showing activity does not change any row's position, in a list the operator has reordered.
14. With the list holding the keyboard, ⌥⌘↓ moves the highlighted focus down one place in its group, the highlight follows, and the move persists. At the group's end it does nothing. ↑/↓/Return/Esc behave as before.
15. VoiceOver: each draggable row offers Move Up and Move Down, and using one moves the row and announces the new position ("Moved to 2 of 3 in Nostromo").
16. A daemon list update arriving mid-drag (a focus added or a summary changed) neither cancels the drag nor misplaces the drop. **Ambitious bet**: the list rebuilds on such updates today, and a drag that fails whenever an agent finishes a turn would make dragging feel broken on a busy day.

## Acceptance criteria: slice 2, projects

17. View ▸ Organize Sidebar shows By Repo and By Project with the current one checked. Clicking the panel's "Focuses" title offers the same two. The choice persists across relaunch and applies to every window.
18. By Project with no projects: the built-ins at the top in canonical order with no header, then every other focus in one No Project section. No org header shows.
19. Move to Project ▸ New Project… on a row asks for a name and creates the project with that focus in it. The project shows as a 28 pt header with no count or pill, above No Project.
20. Dragging a focus from one project into another assigns it, at the drop point. A drop on a header puts it last. A drop in No Project removes it from its project. Each persists across relaunch.
21. In By Project, a row with no user label reads "Agent in Repo", and inside a project there are no repo sub-headers.
22. Dragging a project header moves the project. Header ▸ Move Up / Move Down do the same.
23. An empty project's header shows and accepts drops. No Project is hidden when it has no rows.
24. Rename… changes the name everywhere at once. A blank name, a duplicate (case-insensitive) or a name over 60 characters is refused with a reason. Control and invisible characters are removed.
25. Delete Project… on a project with focuses asks first. Confirming moves its focuses to No Project and closes nothing. An empty project is deleted without asking.
26. A project claims a repo through New Focuses From. A focus created afterwards in that repo appears last in that project. Claiming the same repo in a second project moves the claim, and the first project's checklist no longer shows it checked. Existing focuses do not move.
27. A focus created or resumed in an unclaimed repo, and a new no-codebase focus, appears last in No Project.
28. Move to Project works in By Repo: switching to By Project shows the focus in that project.
29. With the list holding the keyboard in By Project, ⌥⌘↓ on a project's last focus moves it to the top of the next project, or into No Project. ⇧⌘M opens the Move to Project menu at the highlighted row, and the menu is usable with arrows and Return.
30. VoiceOver: rows offer Move to Project…; a project header reads "<name>, project, N focuses".
31. Switching modes and back leaves both orders as they were: By Repo order and By Project order are kept separately.
32. The organisation is not visible from a paired phone, from another Mac, or through any MCP tool. The daemon's state contains no project name. (Checked by inspecting what the daemon stores and sends.)

## Acceptance criteria: slice 3, collapsible sections

33. Clicking an org, repo group, project or No Project header collapses it to the header alone. Clicking again expands it. Each section's state persists across relaunch and is the same in every window.
34. A collapsed header shows the red bar when any member is blocked, the amber bar when any member is waiting, and the blue bar when the active focus is inside. Each is in its fixed slot, with the contrast `docs/sidebar-badges.md` pins for rows. The bars clear when the condition clears.
35. ↑/↓ skip rows in collapsed sections. Switching to a focus inside a collapsed section by a notification, History or a deep link expands that section and shows the row.
36. VoiceOver reads a collapsed header's state and its members' attention ("Nostromo, project, collapsed, 4 focuses, 1 blocking"), and offers Expand.
37. A drop on a collapsed project's header puts the focus last in it, and the section stays collapsed.

---

## In scope

- Two modes, By Repo and By Project; manual order of focuses and of sections; persistence per Mac.
- Projects: create, rename, delete, order, assign by drag, menu or keyboard; repo claims for new focuses.
- Drag with insertion line, auto-scroll, cancel; keyboard and VoiceOver equivalents.
- Collapsible sections with aggregated bars (slice 3).

## Out of scope

- **iPhone and iPad.** The phone keeps its own grouping (by host, then today's rules). The Mac and the phone will show different orders; that is accepted. A later slice may let project names travel, under the #569 rules above.
- Sorting by attention, activity or recency; a "needs you first" view.
- Search, type-to-filter, smart filters, rule kinds beyond repo claims (no "cwd under a path", no agent-type rules).
- Archiving, hiding or muting focuses; a focus in more than one project.
- Reordering built-ins, or putting a built-in in a project.
- Changing a focus's org, or dragging between orgs.
- Parent/child focuses; nesting projects.
- Syncing organisation between Tokyo, Sendai and Kobe.
- Multi-select drag; an undo command.
- Anything in the collapsed 36 pt column.

## Product risks

- **Collapsing hides urgency.** A blocked agent inside a collapsed section is only one red bar on a header. Hence the aggregated bars (criterion 34) are part of collapsing itself, not an extra.
- **Projects rot.** Hand-assigned groups go stale as work ends, and No Project fills up. Repo claims cover the common case. Watch whether No Project becomes the biggest section; if it does, the project model is wrong, not the operator.
- **Drag collides with click.** The list is clicked dozens of times an hour. A drag threshold that is too small turns clicks into accidental moves; too large, and dragging feels sticky. Criterion 6 pins the click path.
- **Conflict with the in-flight sidebar work.** This touches the same files as the sidebar rebuild and PR #614: `macOS/Nostromo/UI/TabBarView.swift` (rows, headers, rebuild), `UI/NavTabItem.swift` (rows; #614 is open on it), `UI/SidenavGrouping.swift` (ordering), `UI/Sidebar/SidebarKeyboard.swift` and `SidebarController.swift` (the list's keys: ⌥⌘↑/↓ and ⇧⌘M are new, and today every ⌘ key is swallowed), `UI/Sidebar/SidebarMenu.swift` and the main menu (View ▸ Organize Sidebar), the panel header in `SidebarContainerView.swift` (the clickable title), and `Data/FocusStore.swift` (identity, creation). Slice 1 should start after #614 merges, and be sequenced with Hudson's sidebar slice 2 (appearance) so the two do not edit the list at once.
- **The list is not a native table.** It is a hand-built stack of row views rebuilt from scratch on change. Drag and drop, auto-scroll and the insertion line will not come for free. That is Archie's to weigh, but it is why criterion 16 is a bet.
- **Accessibility drifts.** Drag is mouse-only by nature. The keyboard and VoiceOver paths are acceptance criteria in the same slice as the drag, not follow-ups.

## Decisions for the operator

My recommendation first, then the main alternative.

1. **Modes for v1.** *Recommend:* By Repo (default, today's layout made reorderable) and By Project, with no separate "Manual" mode. By Project with no projects already is a flat manual list. *Alternative:* a third, flat Manual mode.
2. **Org headers in By Project.** *Recommend:* hidden. Projects are the top level, which saves a header line per org and keeps two levels of headers out of the list. *Alternative:* keep Carefeed / Personal above the projects.
3. **Section order.** *Recommend:* manual in both modes. Repo groups start alphabetical and are then dragged; projects are in creation order and then dragged. *Alternative:* repo groups stay alphabetical, so "within their sections" is literal and only focuses move.
4. **How a focus gets into a project.** *Recommend:* by drag, by the row's Move to Project menu, and by repo claims for new focuses; one project per focus. *Alternative:* no claims in v1 (every new focus lands in No Project), or path rules ("cwd under ~/Code/x").
5. **Built-ins.** *Recommend:* fixed at the top in canonical order, not draggable, never in a project. *Alternative:* let them be reordered among themselves.
6. **Collapsible sections.** *Recommend:* yes, as slice 3, with aggregated bars on the collapsed header. *Alternative:* no collapsing; density comes only from the condensed rows.
7. **Attention.** *Recommend:* order never changes on state, in any mode. *Alternative:* a mode that floats blocked focuses to the top, which contradicts the fixed-bar principle.
8. **Where it lives.** *Recommend:* per Mac, an app preference that never leaves the Mac, the same in every window and display. *Alternative:* kept by each Mac's daemon so a future phone slice can show projects. That makes project names user text that travels, and they need the #569 treatment.
9. **Resumed focuses.** *Recommend:* treated as new (claims put them back in the right project; the old position is lost). *Alternative:* remember the old position by conversation, so a resume returns to its old slot.
10. **Where the mode is chosen.** *Recommend:* View ▸ Organize Sidebar plus a click on the panel's "Focuses" title; no default shortcuts; not in Settings, because it is view state rather than a preference. *Alternative:* a segmented control in the panel header (costs header width at 160 pt).
11. **Keyboard keys.** *Recommend:* ⌥⌘↑/↓ to move the highlighted focus, ⇧⌘M for Move to Project, both only while the list holds the keyboard. *Alternative:* ⌥↑/↓ (one modifier fewer, but ⌥-arrows mean word and paragraph moves almost everywhere else on the Mac).
12. **Undo.** *Recommend:* none in v1; moves are reversible by hand, and project deletion asks first. *Alternative:* Edit ▸ Undo Move while the list holds the keyboard.


## Addendum (operator, 2026-12-02): jump to the next focus that needs you

His words: "The one addition I'd make for keys would be to include one that goes to the next focus that needs attention, the one that gets marked as red. If there's just one, it goes to that, and otherwise the keypress cycles through them. No preference on the combo but something ergonomic because I expect to use it a lot to reply quickly."

**Behaviour**
- One key, available everywhere in the app (not only while the list holds the keyboard): it switches to the next focus whose row shows the red bar (slot 1: blocked, a pending approval; after PR #614 also a session problem).
- With exactly one such focus it goes to that one. With several, each press goes to the next, in the list's current visible order from top to bottom, wrapping; starting after the current focus when the current focus is itself one of them. With none, it does nothing visible beyond a brief, quiet indication (no beep storm, no focus change).
- It never reorders the list (decision 7 stands): it moves the selection, not the rows. It works in both modes and into collapsed sections (the section does not need to expand, or expands only if that is how a focus switch already behaves).
- After the switch the keyboard is where a reply can be typed at once (the composer, or the pending approval/decision card if that is what is waiting), following the placement rules of the sidebar keyboard work (#619).
- VoiceOver announces the focus it moved to and why it needs him.

**The key**
- Ergonomic and single-chord, since he will use it constantly. ⌘J is taken (Focus Staged Commands). Candidates for Archie to check against the main menu and the system: ⌃Tab-style cycling is taken by convention for tabs; consider ⌘' or ⌥⌘N or ⌃⌘↓; whatever is chosen appears in the View (or Window) menu as "Next Focus That Needs You", with ⇧ added for "Previous", and is rebindable in the Settings window's Keyboard section (#618) if that section's recorder supports more than one action.

**Open, for the operator (asked 2026-12-02)**
- Does "needs attention" mean the red bar only, or should amber ("waiting on you": the session finished its turn and awaits a reply) be reachable too, either with the same key after the reds are exhausted or with a second key? He said "the one that gets marked as red"; the reply-quickly use case suggests amber matters as well.
- After #614 the red bar also marks a session problem. Include those in the cycle (default: yes, they are red) or only pending approvals?

**Slicing:** this does not depend on drag or projects; it can ship as its own small slice, first.

**Acceptance (to be numbered into the plan):** one red focus: the key selects it from anywhere, keyboard ready to answer; three red focuses: three presses visit each once in visible order and the fourth returns to the first; none: no focus change; the list order is unchanged after any number of presses; works with the sidebar unpinned/collapsed; VoiceOver announcement; the menu item shows the key and is disabled when there is nothing to jump to.


**Assumed for planning (the operator was asked on 2026-12-02 and did not change it):** the jump key cycles the RED rows only, as he said, and that includes a session problem (red after #614). Amber is not in the cycle in v1; adding it later (same key after the reds, or a second key) must be a small change, so keep the "which rows qualify" rule in one place.

## Addendum (operator via the Hudson session, 2026-12-03): the built-in focuses stay pinned at the top

His words, relayed: "Can we have the focus sidebar keep the standard four focuses (Fred, Mother, Perri, and Teri) showing, and scrolling slides the list up under as needed?" He saw a prototype in Hudson's scratch app (a fixed block under the "Focuses" header, a divider, then the scroll view) and said "Looks good".

**Behaviour**
- The built-in focuses form a fixed block that does NOT scroll: it stays visible while the rest of the list scrolls beneath it, separated by a divider. This PRD already makes the built-ins a fixed block at the top in canonical order (decision 5: not draggable, never in a project); what is new is that the block does not scroll away.
- The keyboard path (the row order used for ↑/↓, the keyboard highlight, scroll-to-visible), the jump-to-attention key and VoiceOver order run through both parts as one list: built-ins first, then the scrolling rows. A built-in can be red and is part of the jump cycle.
- Applies in both modes (By Repo, By Project) and with collapsed sections.

**Implementation note for the plan (from Hudson):** in `TabBarView` today every row, built-ins included, is a subview of the one scroll view's document view, so this needs a non-scrolling container above the scroll view (or a sticky header). Hudson is not editing `TabBarView`; this belongs to the focus-list plans (fold into slice 1a, or its own small slice before it).

**Open, for the operator (not decided; asked 2026-12-03)**
1. Huey: he named four (Fred, Mother, Perri, Teri). Today the built-ins are grouped by organisation (those four under Carefeed; Huey under Personal) and this PRD's fixed block lists five. Does Huey join the pinned block or scroll with the rest?
2. On a small display, how tall may the pinned block get before the scrolling part is too short (four or five 40 pt rows is 160–200 pt), and does the organisation header above the built-ins stay?

**Related, on Hudson's side (not queued):** a floating look for the unpinned panel (a rounded glass card inset about 8 pt), which touches `SidebarContainerView`, `SidebarModel` metrics and the toggle's position; the later `onTitleClick` on the "Focuses" title (slice 2a) is in the same header row: tell Hudson before queueing that slice.

**Answered by the operator (relayed by the Hudson session, 2026-12-03; to be confirmed when he gives the go):** "Let's move Huey to the block at the top, and I think the Carefeed label moves to below the fold, above the focuses that are on Carefeed repos, like how Personal is over thehammer repos." So the pinned, non-scrolling block is Fred, Mother, Perri, Teri, Huey, in that order, with NO organisation header inside or above it; in the scrolling part "CAREFEED" heads the focuses on Carefeed repos exactly as "PERSONAL" heads the focuses on thehammer repos today (By Repo mode; in By Project the org headers are hidden per decision 2). Open point 1 above is closed. Open point 2 is half-answered (the org header does not stay above the block); still open: the block is five 40 pt rows = 200 pt: what happens on a window too short to show it plus a useful scrolling area.
