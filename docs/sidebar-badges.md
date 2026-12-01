# Sidebar badges: blocking, waiting, the attention dot and the activity bar

A focus row in the sidebar can say three different things about the operator. They are different
on purpose: an agent that is **stopped until you act** must not look like a focus with a long to-do
list.

| Mark | Meaning | Where it comes from | Look |
|---|---|---|---|
| **Blocking** bar (slot 1) + row fill | An agent is stopped until you decide. | A pending approval (`NeedsYouReason.approvalPending`). | A red 3 pt bar (`Theme.needsYouNow`) at x = 3 on the row's leading edge, and the red-tinted row fill. The count is in the row's tooltip and VoiceOver label. The same red bar also shows for a **problem** (below), without the fill. |
| **Waiting** bar (slot 2) | Nothing is stalled, but something wants you. | Tracker items marked needs-you (`trackerWaiting`, which includes un-run staged commands), Mother holds and awaiting jobs (`motherHold`, `motherAwaiting`, `motherAttention`), one of your open PRs that needs you (`prAttention`: the daemon marks the row `pill`, its owner is a known open focus, it is not a draft, and that focus has not been told about its current state; a notify clears it, a new failing check, change request or comment raises it again) and anything else (`other`). | An amber 3 pt bar (`Theme.waitingPillText`) at x = 6. The count is in the row's tooltip and VoiceOver label. It never changes the row's fill. |
| **Attention dot** | An open decision (AskUserQuestion) is waiting. | `NeedsYouReason.decisionOpen`, via the attention registry. | Purple dot on the title line. Unchanged; open decisions are counted in neither bar. |

### The leading bars

Every row has four fixed 3 pt bar slots at its leading edge (`NavRowHighlight.slots`, 12 pt in all):

| Slot | x | Colour | Height | Says |
|---|---|---|---|---|
| 0 | 0 | blue `Theme.cornflower` | full | the active focus |
| 1 | 3 | red `Theme.needsYouNow` | full | **blocked** on you (a pending approval) **or** its session has a **problem** |
| 2 | 6 | amber `Theme.waitingPillText` | full | something is waiting on you |
| 3 | 9 | near-white blue-grey `Theme.focusActivityBar` | **full** = unread, **half** = activity | something happened since you looked |

A bar's place depends only on its slot, so a bar never moves when another appears or clears, and an absent bar
leaves its slot empty. The four columns line up down the list. The bars are not click or hover targets; the row's
tooltip and VoiceOver label carry the words (`2 approvals blocking`, `7 items waiting`, `3 new messages`,
`Problem: the session crashed`).

The row's fill is red (`Theme.blockingRowFill`) when **blocked** (a pending approval), cornflower at 12% when
active (and not blocked), and none otherwise. It is never yellow: waiting adds only the amber bar. **A problem
alone gets the red bar and no fill**; the fill rule is unchanged. (Problems are not part of the needs-you counts:
`NeedsYouReason` has no problem case, so a problem never counts as a blocking or a waiting item.)

The name starts at x = 18 (`NavTabItem.nameLeading`: the 12 pt of bar slots plus a 6 pt gap; an indented row adds
`Theme.navChildIndent`) whatever bars show. It used to start at 22 (the 9 pt of three slots, then room for the
activity mark). A no-codebase row (below) starts its name at 30.

Contrast (WCAG, non-text needs 3:1), on the bar / the active fill / the blocking fill (computed the way the
tests do, over `Theme.bgBar`; each is pinned at 3:1 in `NeedsYouBarsContrastTests` and `FocusActivityColorTests`):
blue `Theme.cornflower` 6.1 / 5.1 / 5.3; red `Theme.needsYouNow` 3.8 / 3.2 / 3.3; amber `Theme.waitingPillText`
9.4 / 8.0 / 8.3; activity bar `Theme.focusActivityBar` 13.1 / 11.1 / 11.5. The red also sits on the active fill
now (a problem on the selected row has no red fill under it), which the old 205/44/44 red missed by 2.90:1; it
is 214/52/52 (white text on it is 4.8:1, still AA).

## Activity bar: something happened since you looked

A second, much quieter question: *has anything happened in this focus since I last looked at it?* It is
answered by slot 3, in a slot reserved on every row (and, for a problem, by the red slot). A bar appearing or
going moves nothing: the row's height, the name's frame and the other bars are identical in every state. It
never animates, never makes a sound, never notifies.

| State | Meaning | Look |
|---|---|---|
| none | Nothing new since you last looked. | (slot 3 empty) |
| **Activity** | The agent completed turns, but wrote no message and had no problem. | A **half-height** bar in slot 3, centred vertically (a quarter of the row's height above and below it). |
| **Unread** | The agent wrote messages you have not seen. Hover: `N new messages`. | A **full-height** bar in slot 3. |
| **Problem** | Something went wrong: the session crashed or was stopped, a turn ended in an error, a message was held or could not be sent, a turn finished without a reply. Hover says which (from `last_problem`). | The **red bar** (slot 1), no row fill. Slot 3 stays empty. |

Precedence: **Problem > Unread > Activity > none**. Unread and activity differ in height, a cue that does not rest
on colour; both use `Theme.focusActivityBar`. That colour is near white (210/220/240) on purpose: the earlier
cornflower-grey `Theme.focusMark` (130/150/190) has the same luminance as the blue active bar in slot 0 (1.0:1),
so side by side the two could be mistaken for each other. `focusActivityBar` is 2.16:1 against `cornflower` and
about 0.72 apart in RGB (pinned in `FocusActivityColorTests`), and is not the red, the amber or the purple
decision dot. A focus that also has a blocking or waiting bar shows its activity bar as well: they answer
different questions.

The row's **tooltip** says it in words, one line each: the counts (`1 approval blocking`), then the activity
line (`3 new messages`, `Activity since you last looked`, `Problem: the session crashed`), then a regular row's
branch / summary. A row that is blocked and has a problem says both.

VoiceOver: the row's label gains a phrase, composed after the badge's own (`2 approvals blocking, 7 items
waiting, 3 unread responses`): `unread response` / `N unread responses`, `activity since you last looked`,
or `problem: <what happened>`. A row with an activity state and no badge reads `<name>, <phrase>`. The bars are
not separate accessibility elements. Built-in rows (Fred, Mother, Perri, Teri, Huey) get the same bars beside
their own badge.

### No-codebase rows

A focus with no codebase keeps its speech-bubble glyph (`bubble.left`, 8 pt, `Theme.focusMark`). With the
activity mark gone it has no slot to share, so it is drawn on those rows only, between the bars and the name,
starting at x = 18, and the name is shifted right by exactly the glyph's width plus a 4 pt gap (8 + 4 = 12): the
name starts at x = 30 (+ the child indent). That is a static property of the focus, not a state: the glyph never
hides or moves, and the name's x on a no-codebase row is constant whatever bars show. Its tooltip and
VoiceOver text (`No codebase`) are unchanged.

### When a focus counts as seen

A focus is **seen** when it is the visible focus of a **key** window that is on screen. A window that is not
key, a minimised window, a window covered by others, and a hidden app do not count; a focus that is not the
one shown does not count. With several windows, a focus is seen while it is key and visible in any of them.

* At the moment a focus becomes seen its activity clears: what it holds is what you are looking at.
* While it stays seen, anything that arrives is absorbed too, so content that arrives while you look never
  flags. The same arrival while the window is not key (or the focus is not the one shown) does flag.
* **Leaving:** when a focus stops being seen (its window loses key, is switched away, hidden, minimised or
  closed) the app asks for a fresh list at once and records the counters it holds. The first list that names
  the focus after that is taken as seen, so a message you watched arrive mid-turn is not flagged by the
  refresh that follows. Anything counted after that list flags. (What arrives between the leave and that
  reply, one round trip, is absorbed too.)
* **Baseline:** the first time the app sees a focus, or when the daemon's `activity_epoch` for it differs
  from the saved one (a daemon restart, a new Claude session id), the counters are taken as the baseline
  silently. Launching the app, restarting the daemon and rebuilding a session never light up every focus.
  A counter that went *down* within an epoch (it never should) is treated the same way.
* A daemon that sends no counters (older than `focus_activity_v1`) shows nothing.

What was last seen is saved per focus tag in `UserDefaults` under `nostromo.focus.activity.seen` (epoch and
the three counters; at most 200 tags, the least recently saved dropped first, which only means a later
silent baseline; a deleted focus's entry goes with it). It is the operator's own bookkeeping: no app-control
verb and no MCP tool reads or sets it, so an agent cannot mark itself seen (`FocusActivityWiringTests` scans
for it).

**Indirect exposure (accepted):** the activity states are drawn into the row's accessibility label (`unread response`,
`Problem: <what>`), so app-control's `tree`, `find` and `ax` can read them as text, as they already read the
pill labels. That is a read-only, low-sensitivity exposure and a decision, not an oversight. The seen store and its
keys stay unreachable: `FocusActivityWiringTests` pins that no app-control verb (the dispatch list is read from
the source) and no MCP tool names or touches them.

A deleted focus stays forgotten: `forget(tag:)` remembers the tag (memory only; tags are unique and never
reused), so a later list that still names it does not re-baseline it or leave a stale entry.

### Changes to existing tests

* `NavTabItemEnvironmentBadgeTests`: the narrowest stress width went from 100 pt to 110 pt when the activity mark's
  slot was added. The name now starts 4 pt further left than at that point (18 pt, not 22), which only adds room.
* `FocusActivityRowTests`, `NeedsYouPillsTests`, `SidebarTightRowsTests`, `NoCodebaseSidebar*Tests`: the ring / dot /
  "!" mark assertions became bar assertions (slot 3 full or half height, the red slot for a problem, the name at 18
  pt and 30 on a no-codebase row, the row tooltip carrying the activity words).
* `FocusActivityCoordinatorTests` (three) and the end-to-end row test: after a focus is left, the first list is
  now the leave refresh, so they ingest it before the "arrival after leaving flags" step.

### How the counters get to the Mac

The daemon sends the counters (`agent_turns`, `agent_messages`, `agent_problems`, `activity_epoch`,
`last_problem` in `SessionInfo`) **only in reply to `session_list`**; it does not push when one changes. What it
does push is `session_state`. So the app asks again (`SessionListRefresher`, `AppStore`):

* when a `session_state` arrives that **changes** a tag's state (a turn started or finished), coalesced in a
  500 ms window, so a burst is one request;
* at once when a focus becomes seen or stops being seen, when the app comes forward and when the connection comes up;
* every 30 s as a backstop **only while at least one window is visible** (it catches what changes no state:
  a message in the middle of a turn, a problem). No timer runs while the app is hidden or every window is
  minimised; there is no tight polling.

Known limits (from the daemon side): assistant text that arrives with no turn open is not counted; counters
are not persisted by the daemon, so a restart is a new epoch (the app re-baselines); a late line from a killed
process could, rarely, add one count to a new epoch. A daemon push of the counters (instead of the request)
would remove the refresh timers; it is a candidate follow-up, not part of this slice.

## Layout

- **Title line:** (a no-codebase row's speech bubble,) the focus name, its environment tags (`PRODUCTION`) and the
  attention dot (trailing, unchanged). A built-in's own count pill (Fred's unread, Perri's queue) keeps its place on the title line.
- **No second line on a regular focus row:** it is one line, `Theme.navItemHeight` (28 pt). Its branch / summary /
  PR text (and a no-codebase row's words) lives in the row's tooltip and accessibility help, so its height never
  changes when a summary, branch, PR or bar loads or clears.
- **Built-in rows** (Fred, Mother, Perri, Teri) keep their detail line and are `Theme.navItemSubtitleHeight`
  (40 pt) tall: mixed heights in the list are intended.
- **Active and blocked:** both bars show (blue at x = 0, red at x = 3), and the red fill replaces the cornflower
  tint (`NavRowHighlight.style`). **Active and a problem:** both bars show and the cornflower tint stays.

## Counts

`SidebarBadgeModel.needsYouCounts(from:)` splits the app-wide `NeedsYouSnapshot` per focus tag, using
`needsYouClass(of:)`, an exhaustive switch on `NeedsYouReason` (a new reason will not compile until
it is classified). Only items whose source is a focus count. `approvalPending(n)` counts as `n`; the
approvals producer raises one `approvalPending(1)` per request.

The counts are in the row's tooltip and label (a regular row's tooltip also carries its branch / summary).
VoiceOver reads `2 approvals blocking`, `7 items waiting`, or `2 approvals blocking, 7 items waiting`.

## Clicks

- The bars are not buttons. A click anywhere on a row selects its focus. A built-in row (Fred: inbox; Teri: todos)
  with something waiting also follows its deep link, as its waiting pill used to; so does a click on the built-in's
  own count pill.
- The **notification** for a pending approval, when clicked, brings the app forward, selects the
  focus that needs it and expands its card (`ApprovalNotifier.handleClick`, wired in
  `AppDelegate.userNotificationCenter(_:didReceive:)`). It never answers the request.

`nostromo-app approvals badges` reports `{tag, pill, waiting}` per row with a blocking pill (`pill` is
the blocking count, `waiting` the waiting count or null).

## Tracker (T5)

The tracker's "Waiting on you" items feed the **waiting** pill, never the blocking one: a tracker item
marked needs-you is a to-do, not a stalled agent. Producing or changing those items is not part of
the badges; see `docs/mcp/tracker.md`.
