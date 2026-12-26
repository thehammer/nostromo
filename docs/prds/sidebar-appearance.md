---
node_id: sidebar-appearance
title: "Make the focus sidebar a column-style slide-over, and let the operator tune frosted panes"
grain: goal
status: framing
parent_id: null
created: 2026-11-30
updated: 2026-12-01
---
# Make the focus sidebar a column-style slide-over, and let the operator tune frosted panes

Slug: `sidebar-appearance` (Mac app). Author: Ada, 2026-11-30. **Status:** agreed by the operator on 2026-12-01 (the four questions at the end are answered).
Source of the decisions: the operator's verdicts at the screen on 2026-11-30, judging a throwaway scratch app against a written checklist (recorded in a working file that is not in this repository; the verdicts that matter are restated below). Those verdicts are restated here, not reopened. Where this PRD has to settle something the findings do not, it says so and gives the reason; anything that needs the operator is in the last section.

---

## Problem

**The sidebar cannot get out of the way.** In the Mac app the focus list is a fixed 160 pt column down the leading edge of every window, full height, always shown. There is no way to hide it, no shortcut to reach it, and no way to move through it with the keyboard. On a display given over to a terminal or a diff, those 160 pt are spent all day on a list the operator glances at a few times an hour. And when he does want to switch focus from the keyboard, he has to take his hand to the mouse.

**Every surface is the same flat near-black.** Each pane, its tab strip, the sidebar and the bottom bars are hard-coded dark greys (window and pane bodies ~5% white, strips and the sidebar ~7%). Nothing can be adjusted. The operator judged a frosted look in the scratch app (panes drawn at about 70% over a dimmed backdrop, strips matching their panes) and chose it, but wants to tune it over days of real use, which means it has to be a setting, applied live, and kept.

## Audience

One operator, at his desk, with Nostromo filling every display in native full screen (one window per display, each remembering its own focus). He spends long stretches typing in terminals and reading transcripts, diffs and queues; he switches focus many times an hour, often mid-typing. He reads dense text for hours, so legibility beats looks every time. He uses keyboard and mouse about equally and is sensitive to anything that steals a keystroke from a terminal (Esc, control keys). He is the first user, but the defaults must also make sense to someone opening the app for the first time.

## What the app does today (read from the code on 2026-11-30)

| Area | Today |
|---|---|
| Sidebar | Always shown, 160 pt, full height, leading edge, opaque (`bgBar`, ~7% white) with a 1 pt trailing border. Org / repo / focus rows in a scroll list starting 8 pt from the top; a "+" (New Focus) button pinned at the bottom. No toggle, no pin, no shortcut, no keyboard navigation; rows react to mouse clicks only. |
| Row markers | As PR #599 left them (merged 2026-12-01): three fixed 3 pt leading bars per row (blue active, red blocking, amber waiting), no count pills, single-line 28 pt rows (built-ins 40 pt), counts in tooltip and VoiceOver label. |
| Bottom of window | Usage bars (5h / 7d / per-model pace, or a health line with Restart / New session / Dismiss), the activity ticker line, then the status bar. They span from the sidebar's trailing edge to the window's trailing edge; the sidebar runs beside them to the bottom. |
| Pane backgrounds and chrome | Opaque everywhere. Pane bodies near-black (~5%); each tab strip ~7%, a slightly different grey from the body below it. No translucency, no material, no setting. |
| Full screen | Always native full screen; the app re-enters full screen if it is ever left. Title bar and window buttons hidden. Esc is swallowed at window level (so it can never leave full screen). |
| Appearance | Pinned to Dark regardless of the system setting: with macOS set to Light, Nostromo looks the same as in Dark. Several system-drawn controls are only legible because of that pin. |
| Settings | There is no Settings window. Preferences are scattered: transcript mode in the View menu, staging switches in the Terminal menu, model defaults in a popover. |
| Keyboard focus on chrome | Sidebar rows and the "+" are not keyboard targets and draw no focus ring. Tab strip buttons (tab and close ×) and the usage-bar health buttons are ordinary buttons: with macOS default keyboard settings they never take the keyboard, but with **System Settings ▸ Keyboard ▸ Keyboard navigation** turned on, Tab can land on them and they draw a focus ring. Inside panes, some controls draw focus rings on purpose (approval card buttons, the review side pane, tool groups, tracker editing). |
| Keyboard after a focus switch | Nothing places the keyboard when a focus is switched or at launch, as far as the code shows: the operator clicks into a pane to type. (Archie to confirm.) |

**Answer to the operator's question, "does the app already keep focus rings off chrome?"**: mostly yes, by accident rather than by rule. With default macOS settings no chrome takes the keyboard. With Keyboard navigation turned on, the tab strip's buttons and the usage bars' health buttons can take it and show a ring. In-pane controls show rings deliberately. This PRD makes the chrome half a rule (see "Keyboard focus belongs to panes").

---

## The experience

### A. The sidebar

#### The column and the panel

- A **column** 36 pt wide runs down the leading edge of every main window, full height. It belongs to the app, not to any focus. At its top sits the **sidebar toggle**. Collapsed, the column shows nothing else: no dots, no counts, no markers.
- The **panel** is today's sidebar (same rows, same 160 pt width, same "+" at the bottom) with a new header row along its top: toggle, then pin, then the title "Focuses". The panel grows from the column: its leading edge is the window's leading edge, and its toggle is drawn exactly where the column's toggle is. So the pointer that just opened it can close it again without moving.
- **Pinned and open**: the panel pushes the panes, usage bars and status bar aside, exactly as the sidebar does today.
- **Unpinned and open**: the panel slides over the panes (and over the leading end of the usage bars and status bar) as glass, showing the content beneath it blurred. Nothing beneath it moves.
- **Collapsed**: only the column. Panes, usage bars and status bar start at the column's trailing edge.

Why the column and not a fully hidden sidebar: the toggle needs a fixed home that is always under the same pixel, and a collapsed sidebar needs a visible way back for someone who has never seen a shortcut. Rejected alternatives, from the scratch app: a toggle in a toolbar (Nostromo has no toolbar in full screen), and edge-hover alone (invisible to a newcomer).

Why 160 pt and not the scratch app's 280 pt: the operator's verdict was on the column behaviour, not on a width, and keeping today's width means that after the update, with the default open-and-pinned state, the panes start exactly where they start today. The rows (and PR #599's geometry) are unchanged.

#### States and transitions

| You do | Collapsed | Open, pinned | Open, unpinned |
|---|---|---|---|
| Click the toggle | Opens (pinned or unpinned per the pin). Panel slides out from the column. | Collapses. Panes widen into the freed space. | Closes. |
| Click the pin | (not visible) | Unpins: panes take back the space and the panel stays open over them. | Pins: panes move aside, panel stays. |
| Click a focus row | (not visible) | Switches to it; panel stays. | Switches to it; panel closes. |
| Click anywhere outside the panel | Normal click | Normal click | Panel closes **and the click lands on what was clicked**, in the same click: a pane takes the keyboard or places the text cursor, a tab is selected, a button acts. |
| Right-click a row | (not visible) | Today's context menu | Today's context menu; the panel stays open while the menu is up. A sheet it opens (Rename…) closes the panel. |
| Scroll or hover outside the panel | Nothing | Nothing | Nothing (only a click closes it). |
| Display resolution change, display added or removed, the app's full-screen exit-and-re-enter | State kept. Toggle in the same place. | State kept. | State kept; the panel's height follows the window. |

Today's equivalent of every cell: the sidebar is always open and pinned; none of these controls exist.

No automatic pinning by window width (the scratch app offered one; no verdict was recorded): a state that changes itself on a display change would break "the toggle and the panel are where I left them".

The open unpinned panel never hides a toast, an approval card or a decision popup: those stay on top of it.

With **Reduce Motion** on, the panel appears and disappears without sliding.

#### Keyboard

- **Show Sidebar** has a keyboard shortcut. The default is **⌘;** (the operator's choice; see the answered questions). It is user-configurable in Settings ▸ Keyboard. Neither ⌃⌘S, judged awkward, nor plain ⌃A, which the shell needs, may be the default. It is listed in the View menu next to **Pin Sidebar** (a checkmark item, no default shortcut), and it works wherever the keyboard is in a main window, including a terminal.
- Pressing the shortcut:
  - Collapsed: opens the panel (pinned or unpinned per the pin) and puts the keyboard in the list.
  - Open, keyboard in a pane: puts the keyboard in the list (does not close it).
  - Open, keyboard already in the list: same as Esc.
- In the list, the highlight starts on the **active focus**. ↓ and ↑ move it over focus rows only (org and repo headers are skipped) and stop at the ends. Typed letters do nothing and never reach the pane behind.
- **Return** switches to the highlighted focus. An unpinned panel closes; a pinned one stays. The keyboard lands in the newly shown focus's pane that last had it, or its message input if none did. It is never left nowhere. (Return on the focus already shown behaves as Esc.)
- **Esc** returns the keyboard to exactly the pane that had it when the list took it, and typing goes there at once. An unpinned panel closes; a pinned panel stays open.
- **Esc belongs to the pane unless the list holds the keyboard.** With the unpinned panel open by mouse and the keyboard in a terminal, Esc goes to the terminal (vim gets it) and the panel stays open. Reason: the operator presses Esc in terminals constantly; a sidebar that eats it would be worse than one that needs a click to close. Today the window swallows Esc so it can never leave full screen, and a second Esc straight after leaving an approval card with Esc collapses that card. Both stay as they are: the list takes Esc only while it holds the keyboard, and an Esc that an approval card has just used is not also taken by the sidebar.
- **Mouse switching also places the keyboard**: clicking a focus row lands the keyboard in that focus's pane as for Return. Reason: the same rule ("never left nowhere") for both paths; today the operator must click again into the pane.

The shortcut is a **user setting** (Settings ▸ Keyboard, below). Recording a new one takes effect at once (the View menu shows it) and survives relaunch. The recorder:
- refuses a key with no modifier;
- refuses a combination already used by a Nostromo menu item, and names that item;
- accepts a control-letter combination without ⌘ only after warning that terminal programs will no longer receive that key;
- allows "no shortcut" (the View menu item still works);
- has **Restore Default**.

#### Keyboard focus belongs to panes

No chrome in a main window takes the keyboard or draws a focus ring: the sidebar toggle, pin, rows and "+", the tab strip (tabs and close ×), the usage bars' health buttons, and the status bar. Clicking any of them never takes the keyboard from the pane that had it. This holds with macOS Keyboard navigation off **and on**. Every chrome action keeps a keyboard path through the menus (Show Sidebar, Pin Sidebar, New Focus ⌘N, and so on).

This changes today's behaviour only for people with Keyboard navigation on, who can currently Tab onto tab buttons. That path goes away; keyboard tab switching is a later item (see Out of scope).

The in-pane controls that draw rings today (approval card buttons and the like) keep them: the rule covers chrome only (the operator's answer; see the answered questions).

#### What is remembered

- **Open** and **pinned**, per display, alongside the focus each display already remembers. Reason: a laptop screen and a 5K display reasonably want different answers, and the app already keys per-window memory by display.
- **Default on first launch (no saved state): open and pinned**, so a first-time user sees a permanent sidebar that is one click from hidden.
- Width is not adjustable and so not remembered.

#### Accessibility (sidebar)

- VoiceOver reads the toggle as a button labelled **"Hide Sidebar"** when open and **"Show Sidebar"** when collapsed, and the pin as **"Pin Sidebar"** with a checked/unchecked state. Both can be pressed with the VoiceOver cursor (which does not need keyboard focus, so "no focus on chrome" does not lock VoiceOver out).
- Row labels are PR #599's (counts and status in the label).
- With Reduce Transparency or Increase Contrast on, the unpinned panel is opaque.

### B. Appearance

#### The look

- **Nostromo stays strictly native full screen.** In full screen nothing of the desktop shows through anything, at any setting. The system material gives a flat tint there, and that is accepted. Real see-through glass and an app-drawn backdrop picture are out of scope.
- **Each pane's own background is drawn at an adjustable opacity ("pane opacity") over a backdrop that can be darkened ("backdrop dim").** The backdrop is either the **system material** or a **custom colour** the operator picks.
- **Header and body are one material.** A pane's tab strip always has exactly its body's treatment: same tint, same opacity, no seam of a different grey. Translucent strips over solid panes were rejected at the screen; so is today's slightly different strip grey.
- **The usage bars, the activity ticker line and the status bar take the pane treatment too.** Not judged at the screen; my decision, because solid bars under frosted panes would be the rejected "chrome and content differ" look turned upside down. The operator judges it in slice 2.
- **The sidebar:** the column and a pinned panel are opaque (nothing of the app is beneath them). An unpinned open panel is real glass over the app's own content.
- Gutters between panes, rounded "cards" (the scratch app's Canvas look) and terminal-only tint are not part of this.
- Separate windows (Settings, Approvals log, background task windows, Devices), sheets, popovers and menus are unchanged.

#### Settings

A new **Settings window** (Nostromo ▸ Settings…, ⌘,), the standard Mac home for preferences. (The author's choice: the operator asked for settings, not for a window. He judges it in slice 1.) It has two sections in this PRD; slice 1 ships Keyboard, slice 2 adds Appearance.

**Appearance**

| Setting | Control | Range | Default |
|---|---|---|---|
| Pane opacity | Slider with the value shown as a percentage | 50% to 100% | 70% |
| Backdrop dim | Slider with the value shown as a percentage | 0% to 100% | 70% |
| Backdrop | Choice: System material / Custom colour | | System material |
| Colour | Standard macOS colour well, enabled only for Custom colour | any opaque colour | a dark warm grey (the scratch app's custom value), so switching source first time looks close to what was judged |

Ranges: the operator found 50% to 90% pane opacity comfortable; 100% is included so "opaque, like before" is one drag away; below 50% is excluded because dense text was never judged there.

**Restore Defaults** (one button for the section) sets all four back to the table's defaults, live.

**"Applies live" means:** while a slider is dragged or a colour is being picked, every main window on every display changes continuously with it; there is no Apply button and no relaunch. The Settings window opens in front of the full-screen window on the current display without switching Spaces, so the operator watches the panes change behind it. The value is kept the moment it changes: quitting (or a crash) straight after still brings it back on relaunch. Settings are app-wide (all displays, all focuses).

**Keyboard**: the Show Sidebar shortcut recorder described above, with Restore Default.

#### Legibility floor

Decision (the author's, not judged by the operator at the screen; he judges it in slice 2): **the app does not let the settings make text unreadable.** Whatever the four settings say, body text in every pane keeps at least **4.5:1** against what is actually drawn behind it, and secondary text keeps at least the contrast it has today at the opaque setting, and never below 3:1. Both figures are targets, not measurements: 4.5:1 is the WCAG AA threshold for body text and 3:1 its threshold for large text and interface marks. When a combination would break that (for example a pale custom colour, no dim, 50% opacity), what is drawn stays legible, and Settings says so next to the controls: "Dimmed further to keep text readable." The stored values stay what the operator chose. How the app keeps it legible is Archie's to design; drawing a darker backdrop than asked is the obvious way and is what the message assumes.

Rejected: "nothing stops it, Restore Defaults is the way back". Settings itself would stay readable, but a full-screen app whose every pane is unreadable is a bad state to be one colour-well drag away from, and the operator is tuning by eye over days, not testing extremes.

#### What every pane owes under translucency

Applies to all panes in main windows. "The wash" is the pane background at pane opacity over the dimmed backdrop.

| Pane | Must hold |
|---|---|
| All panes | The wash covers the whole pane uniformly: empty space under short content, overscroll (elastic bounce) areas, and behind the scroll bars show the same wash, never an opaque patch. Overlay scroll bars stay visible over it. Text selection (key and non-key window) is clearly visible. The legibility floor holds. |
| Tab strips | Same treatment as the pane body. The selected tab and the unread dot stay distinguishable. |
| Terminal | Cells with the terminal's default background take the wash. Cells a program colours explicitly (vim status line, htop bars, a TUI's panels) keep the colour the program set, opaque. The caret (block, bar, underline; blinking or not) and the selection stay clearly visible. **Ambitious bet**: per-cell "default background is translucent, explicit background is solid" is what makes full-screen TUIs still look right; worth fighting for over "the whole terminal is one flat translucency". |
| Transcript | Message text, tool groups and the composer stay legible. Cards, code blocks and the message input keep their own fills over the wash (they hold dense text and controls); the operator judges whether that reads well in slice 2. The jump-to-latest overlay stays legible. |
| Queue (Mother) and other lists (Teri, Fred, Tracker, the PR overview) | Row selection and hover highlights are distinguishable from unselected rows over the wash; status colours keep their meaning. |
| Diff and code | Added, removed and context lines stay distinguishable at 50% pane opacity; syntax colours meet the floor; the line-number gutter takes the wash. |
| Document panes (markdown, tickets) | As transcript: body follows the wash; tables and code blocks keep their fills. |
| Review side pane, approval cards, decision cards | As transcript. An approval card's buttons and their state stay unmistakable. |
| Panes composed from components later (A2UI) | Get the wash by default without the composer doing anything, and cannot opt their text below the floor. Recorded now so the composition work inherits it. |

#### Accessibility overrides

- **Reduce Transparency** (System Settings ▸ Accessibility ▸ Display) on: every pane, strip and bar is drawn opaque (as at pane opacity 100%), and the unpinned sidebar panel is opaque. Settings shows "Reduce Transparency is on: panes are drawn opaque" and the sliders stay movable (their values are kept for when it is turned off). Turning it off restores the operator's look, live, without relaunch.
- **Increase Contrast** on: the same as Reduce Transparency for this PRD. Wider high-contrast work is out of scope.
- Both override the settings; neither changes the stored values.

#### Performance

Targets, unmeasured (the 10% bound is the author's figure, not a measurement), to be measured on the operator's machine at full-screen sizes on the largest display, with all displays' windows open:

- Terminal key-to-echo, read from Debug ▸ Copy terminal latency stats: p95 at default settings no more than 10% worse than at pane opacity 100% on the same machine.
- Scrolling a long transcript and a long diff shows no hitching visible to the eye that is absent at 100%.
- A terminal flooding output (a large `cat`) is not visibly slower than at 100%.
- Idle CPU with nothing changing is not higher than at 100% (translucency must not mean redrawing constantly).

**Fallback:** a pane type that misses its expectation is drawn opaque whenever pane opacity is below 100%, and Settings says which ("Terminals are drawn opaque for speed"). The rest of the window keeps the look. The operator decides whether the result is acceptable.

---

## Hudson

The library behind Nostromo's pane layout (Hudson, public) has a rule today: a pane's content background must be opaque (its SwiftUI container style asserts it in debug builds); only the strip may be translucent. Translucent panes mean that rule becomes **a host's choice**.

Requirement on Hudson, in generic terms (as it may be written in Hudson's own repo, which is public: no product, agent, machine or employer names):

- A host can opt in to translucent content backgrounds for its containers. Without the opt-in, the opacity rule and its debug check stay as they are.
- A host that opts in takes over the legibility responsibility the rule protected; the library draws what it is given.
- A host can give a tab strip exactly the same background treatment as the content below it, so the two read as one surface.

**Where this actually bites:** the Mac app draws its panes and tab strips with its own AppKit containers, not Hudson's SwiftUI containers, so the Mac slices in this PRD do not depend on the Hudson change. It bites on iOS, where the pane containers and tab strips are Hudson's SwiftUI ones, and on the Mac only if pane containers (for example A2UI-composed panes) later move into Hudson's SwiftUI containers. So the Hudson change should land before any host sets a translucent content background, but it is not on this PRD's critical path.

## Platforms

**Mac only.** iPhone and iPad are out of scope for both the sidebar and the appearance settings. Reason: the decisions were made at a Mac screen in full screen, the iOS apps have their own navigation shapes (see the iPhone and iPad visions), and their panes use the Hudson containers whose rule has to change first. When iOS takes this up, it starts from the Hudson opt-in above and its own judging session.

---

## Slices

Each slice ships on its own and is judged at the screen before the next. Every check below is also done with **macOS set to Light**: because the app is pinned to Dark, the expected result is "looks identical to Dark". (A Light look for Nostromo itself is out of scope.)

### Slice 1: the sidebar column (with Settings ▸ Keyboard)

Why first: it changes daily navigation, needs no appearance work, and its one glass element (the unpinned panel over today's opaque panes) can be judged alone.

1. With no saved state, every main window shows the sidebar open and pinned; the panes start the same distance from the leading edge as before the update; the rows are the same.
2. The panel's top row shows the toggle at the top of the leading column, the pin to its right, then "Focuses".
3. Pinned: clicking the toggle collapses to a 36 pt column with only the toggle in it, and the panes, usage bars and status bar widen to start at the column. The toggle has not moved on screen. A second click in the same place reopens it and the panes move back.
4. Unpin, collapse, then click the toggle: the panel opens over the panes as glass (content beneath visible, blurred) and nothing beneath it moves.
5. Unpinned and open: one click on a terminal, a tab, a transcript link and a button each closes the panel and does what that click does without the panel, in the same click.
6. Clicking a row: unpinned, it switches focus and closes; pinned, it switches and stays. Either way, typing straight afterwards goes into the new focus's pane (the one that last had the keyboard, else its message input).
7. Pinning an open unpinned panel pushes the panes aside; unpinning an open pinned panel lets the panes slide back under it while it stays open.
8. From a terminal, press the shortcut: the panel opens with the active focus highlighted, and typed letters no longer reach the terminal. ↓ ↓ moves two focus rows (headers skipped); ↑ at the top stays put. Esc: typing goes to the same terminal again; an unpinned panel has closed, a pinned one is still open.
9. Same start, ↓ then Return: the highlighted focus is shown and typing goes into it.
10. With the unpinned panel open by mouse and vim running in the terminal holding the keyboard, Esc reaches vim and the panel stays open. With an approval card showing, Esc on the card and a second Esc behave as they do today (the card collapses), whether or not the panel is open.
11. The View menu lists Show Sidebar (with its shortcut) and Pin Sidebar (checkmark); both work from a terminal.
12. Settings… (⌘,) opens over the full-screen window without switching Spaces. In Keyboard, recording a new shortcut changes the View menu immediately and works immediately; it survives relaunch; a bare key is refused; a combination used by a menu item is refused with that item named; ⌃A is accepted only after the terminal warning; Restore Default brings back the default.
13. Quit and relaunch: each display's window comes back with the open and pinned state it had; two displays can differ.
14. A display change (resolution, unplug and replug) and the app's full-screen exit and re-entry leave each window's sidebar state and toggle position unchanged.
15. With Keyboard navigation off and on: no focus ring ever appears on the toggle, pin, rows, "+", tab buttons, close ×, or usage-bar buttons; clicking any of them leaves the keyboard where it was.
16. VoiceOver reads "Hide Sidebar" / "Show Sidebar" and "Pin Sidebar, checked/unchecked", and both work from the VoiceOver cursor.
17. Reduce Motion: the panel appears and disappears without sliding. Reduce Transparency or Increase Contrast: the unpinned panel is opaque.
18. Over the glass panel, with a busy diff beneath it, row labels stay readable and PR #599's bars keep the contrast #599 measured (at least 3:1 for bars, 4.5:1 for labels).
19. A toast, an approval card and a decision popup are never hidden by the open panel.
20. **The operator judges two things he did not see in the scratch app:** the panel at today's 160 pt width (the scratch app's was 280 pt), and a Settings window as the home for the shortcut. Either can be changed on his word without reopening the rest.

### Slice 2: appearance settings

1. With no saved settings: pane opacity 70%, backdrop dim 70%, system material. In every pane the tab strip and the body show the same treatment with no seam; the usage bars, ticker line and status bar match.
2. Settings ▸ Appearance shows the four settings with the ranges and defaults above, and Restore Defaults.
3. Dragging either slider changes every main window on every display while dragging. Choosing Custom colour and dragging in the colour picker does the same. Quitting straight after a change and relaunching shows the changed look.
4. Pane opacity 100% looks like today's opaque panes (apart from strips now matching bodies).
5. At no setting does desktop picture detail show anywhere in a full-screen window.
6. Custom colour white, dim 0%, opacity 50%: all text is still readable (body at least 4.5:1) and Settings shows "Dimmed further to keep text readable".
7. Each pane type in the table above passes its row at the default and at 50%: uniform wash including empty and overscroll areas; selection, caret and scroll bars visible; diff lines distinguishable.
8. In a terminal running vim and htop, default-background cells show the wash and program-coloured cells stay solid (**ambitious bet**).
9. The column and a pinned panel are opaque; an unpinned open panel is glass.
10. Reduce Transparency on: everything opaque, Settings shows the note, values kept; off again: the look returns live. Same for Increase Contrast.
11. The default look is the same across five relaunches (**ambitious bet**: the scratch app's system tint varied between launches for unknown reasons; if this cannot be made stable, that is Archie's to show, and the custom colour is the operator's escape).
12. The performance targets above hold, or the fallback is visible in Settings for the pane type that missed.
13. The Settings window, Approvals log, task windows, sheets and popovers look as they did.
14. **The operator judges two things he did not see in the scratch app:** the usage bars, activity ticker and status bar taking the pane treatment, and the legibility floor (whether "Dimmed further to keep text readable" is welcome or in the way when he pushes the settings). Either can be changed on his word without reopening the rest.

### Not a slice: the Hudson opt-in

Lands in Hudson whenever convenient, independently; required before iOS or any Hudson-contained Mac pane goes translucent.

---

## In scope

- The column, toggle, pin, glass slide-over, persistence and keyboard path described above, in all main windows.
- Keyboard placement after a focus switch (mouse or keyboard).
- No keyboard focus and no focus rings on main-window chrome.
- A Settings window with Keyboard (slice 1) and Appearance (slice 2).
- Pane opacity, backdrop dim, backdrop source and colour; legibility floor; Reduce Transparency and Increase Contrast overrides; the performance expectation and fallback.
- Strips, usage bars, ticker line and status bar sharing the pane treatment.

## Out of scope

- **Later ideas, recorded:** a pull tab or edge hover on the collapsed column (below the toggle) to open the panel; turning the usage bars vertical inside the collapsed column.
- A hidden-state signal on the collapsed column. The dot rail was judged noise; a count badge was never seen (scratch bug) and is unjudged, not rejected.
- Resizable sidebar width; automatic pinning by window width; type-to-filter in the list.
- Changes to the rows themselves (that is PR #599's).
- Real see-through glass (needs non-full-screen windows: the future "window manager" direction) and an app-drawn backdrop picture.
- Gutters, rounded pane cards, terminal-only tint, per-focus or per-display appearance.
- A Light look for Nostromo; wider Increase Contrast work.
- Keyboard switching between tabs within a pane (the path some users had through Keyboard navigation goes away; a dedicated shortcut is a later item).
- iPhone and iPad.
- Settings beyond the two sections here (moving the scattered preferences into Settings is a later tidy-up).

## Product risks

- **A blocked agent goes unnoticed while the sidebar is collapsed.** With no hidden-state signal, the red bar is invisible. Mitigated by the default (open and pinned) and by approval cards in the focus itself; the count badge is the obvious next step if it bites.
- **The shortcut fights terminal programs.** Any control-key default steals a key from someone's shell or editor; hence a ⌘ default and the recorder's warning.
- **Frosted panes tire the eyes over a long day.** That is why the look is a setting with a 100% end and a floor, not a fixed style.
- **The system tint is unstable** (brownish, varying between launches in the scratch app). The default might look different from one morning to the next; the custom colour exists partly for that.
- **Click-outside-to-close surprises.** A click meant only to dismiss the panel also acts on what is under it. Judged acceptable at the screen; the toggle and Esc are the no-side-effect ways to close.
- **The first Settings window sets a precedent** that other preferences will be pushed into; keep it to these two sections until a deliberate tidy-up.
- **The menu bar in full screen** slides down when the pointer reaches the top edge; the toggle sits in the top-left 36 pt and must stay clickable without the menu bar covering it.

## Interaction with PR #599 (sidebar markers)

PR #599 merged on 2026-12-01 and changed the rows: three fixed leading bars at x 0 / 3 / 6, labels at x 22, no count pills, 28 pt rows, counts in tooltip and VoiceOver (figures as its description gave them; the plan must read them from `main`). This PRD:

- does not change rows, their markers, heights, tooltips or labels;
- keeps the panel 160 pt wide with its leading edge at the window's edge, so #599's bars stay at the window edge and its geometry holds unchanged;
- adds a 36 pt header row above the list (toggle, pin, title), which moves the list down by about 28 pt and nothing else;
- shows no markers in the collapsed column (consistent with "no hidden-state signal");
- requires #599's measured contrasts to hold over the unpinned glass panel (slice 1, check 18). The pinned panel stays opaque at today's colour, so #599's measurements there stay valid.

Since #599 has landed, this work builds on its rows as they are on `main`.

---

## Questions put to the operator, and his answers

Hammer answered all four on 2026-12-01.

1. **The default Show Sidebar shortcut.** **Answer: ⌘;** Ada recommended ⌘E (one modifier, left hand, unused in Nostromo, and the terminal never sees ⌘ keys). Rejected because ⌘E is "Use Selection for Find" in macOS text views, which the transcript and diff panes would lose. ⌘; is "Check Document Now" in apps that carry the standard Spelling menu; Nostromo's menus have no Spelling items today (checked on `main`, 2026-12-01), so it is free. The plan must confirm no pane's text view answers it. It is configurable either way. (⌘1 to ⌘9 stay free for possible direct focus jumps later; ⌘\ is avoided because password managers commonly take it.)
2. **"No focus rings in the main window": chrome only, or inside panes too?** **Answer: chrome only.** Some in-pane controls show a ring on purpose today (approval card buttons, the review side pane, tool groups, tracker editing) so that keyboard approval is not done blind. They keep it.
3. **Open and pinned remembered per display, or one state for the whole app?** **Answer: per display,** matching how each display already remembers its focus.
4. **Should slice 1 carry an off-by-default count badge on the toggle so it can finally be judged?** **Answer: no.** Ship without, live with the default (open and pinned) for a week, and add it only if a collapsed sidebar ever hides something that mattered.

---

## Evidence for "today" (where current behaviour was read)

`macOS/Nostromo/UI/MainLayout.swift` (sidebar, usage bars, status bar, overlay placement), `UI/TabBarView.swift` and `UI/NavTabItem.swift` (sidebar), `UI/Views/TabRegionView.swift` (tab strips), `UI/Theme.swift` (colours, 160 pt width), `NostromoWindow.swift` and `AppDelegate.swift` (full screen, Esc), `Data/AppAppearance.swift` (Dark pin), `MainMenu.swift` (menus, shortcuts, no Settings). Hudson: `swift/Sources/HudsonSwiftUI/ContainerStyle.swift` at `959a118`. PR #599 as of 2026-11-30.
