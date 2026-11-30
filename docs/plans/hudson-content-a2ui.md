# Hudson content: mapping Nostromo and Maisie onto A2UI

**Status:** adopted 2026-11-30 after the spike; see "Spike result". Companion
to Hudson's `docs/content.md`
([thehammer/hudson](https://github.com/thehammer/hudson)), which holds the
generic argument. This file is the part that names real things: what Nostromo
and Maisie actually show, how each would map, the decision, and the spike
that confirms or overturns it.

## Decision

Hammer agreed the following on 2026-11-29 as a direction, with the spike as
the gate. The spike ran on 2026-11-30 and the gate was met: see "Spike
result". The list below is as it was agreed; where the spike changed a
reason, a note says so.

1. **Composed content travels as A2UI inside a Hudson pane.** Cards, lists,
   forms, the review queue, `json_snapshot`. Hudson does not design a content
   vocabulary of its own.
2. **Document panes stay native.** Code, diffs, PR conversations and
   terminals. Their value is anchors and emphasis, which A2UI does not have.
   (After the spike: the conclusion stands for a different reason. An anchor
   could be expressed as a data path; what a document drawn from A2UI's own
   components lacks is text selection across lines.)
3. **Approvals and decisions stay outside A2UI entirely.** They go through
   Hudson's ask and Nostromo's decision registry. An agent never composes an
   approval card.
4. **Hudson keeps what A2UI lacks:** placement, pane state, audience, and
   whether a surface was actually drawn.
5. **Appearance is ours.** A2UI carries no theming, so the look (including any
   glass material for chrome) is decided in our renderers. (After the spike:
   the stock SwiftUI renderer only partly meets this. Its basic catalog draws
   its own card, button and text field; see "Spike result".)

**The gate.** Adopt if spike parts 1, 2 and 4 are straightforward. Part 3 only
confirms that documents stay native.

**If the SwiftUI renderer is poor** but the protocol holds up: keep A2UI as
the wire format and write our own renderer for it. That is still less work
than inventing a vocabulary, and keeps the web renderers.

**Rejected if** a custom component is as much work as a native pane, or a
SwiftUI surface cannot live in an AppKit pane without focus or scrolling
problems we cannot fix. Then we design a small vocabulary and say so here.

## Review notes (2026-11-30)

Open points for the spike and for adoption. They do not change the direction
above.

1. **Trust rules for agent-composed interface.** Decision 3 covers approvals
   only. A surface an agent composes also carries buttons, text, images and
   links, so the renderer needs stated rules before adoption: no remote
   fetching (an image URL can leak data or load tracking content; allow only
   data the host supplies or an allowlisted origin); a component and function
   allowlist; an action is a NAMED intent sent back to the host, never an
   arbitrary call; a composed surface must not imitate system interface (an
   approval card, a permission prompt); a surface carrying sensitive-class
   data must not reach a shared display or another host (A2UI has no
   sensitivity field, so Hudson's audience rule carries it). Ask: write these
   as a short rules list in this file before the spike's verdict. It is the
   same principle as the event plane's facts versus content: agent-authored
   interface is third-party content that can inform but not instruct.

2. **Spike part 4 (hosting) is mostly answered already.** The Mac app hosts
   every pane's SwiftUI content in an `NSHostingView` today
   (`PaneContentNSView` in `macOS/Nostromo/UI/Views/DynamicFocusView.swift`,
   with `sizingOptions = []` and four edge pins; the comment there records
   why). Ask: narrow part 4 to what is left, which is A2UI's own sizing and
   keyboard focus inside such a pane, next to a terminal.

3. **Make the gate measurable.** "Straightforward" should be recorded as
   numbers. Ask: for the spike result, record lines of code for one custom
   component; whether a data-model update repaints only what changed; scroll
   smoothness at thirty rows; and a focus, scroll and resize checklist
   against a neighbouring AppKit pane.

4. **"Surface" means two things.** In Hudson it is one screen's layout; in
   A2UI it is one interface tree. "A Hudson pane holds one A2UI surface" will
   confuse. Ask: pick distinct words before the docs spread (for example "a
   described interface" for the A2UI one).

5. **Pin the A2UI version first.** Hudson's `docs/prior-art.md` notes the
   repository called v1.0 a candidate while a write-up called it released on
   the same day. Ask: the spike's first step is to pin an exact version or
   commit and record it here.

6. **State and replay.** A2UI is a stateful stream (create, update, data
   model). A device that attaches later needs the current surface replayed,
   so the host must hold each surface's current state. Ask: decide where. The
   daemon plays the agent side for a bound pane, and the pane registry is the
   natural place.

7. **Qualify the unverified spec claims.** "What was not checked" says the
   schemas were not fetched, yet several A2UI facts are stated flatly (no
   anchors or emphasis; no sensitivity marking; reports errors not success;
   theming removed; `formatNumber` / `formatDate`). Ask: read each of these as
   "per the README" until the spike confirms them, and edit the text to say so
   once it has.

8. **Fallback cost.** "Write our own renderer for A2UI" is real work. Ask: the
   gate should say how many components that means for Nostromo's composed
   kinds (`json_snapshot`, `pr_list`, `document`, `ticket`).

## Hand-off

**Update 2026-11-30: the spike is done.** Its result and verdict are under
"Spike result" below. What follows is the hand-off as it stood before the
spike, kept for the record. Next is roadmap step 5 (content and ask): an
adoption design that answers the review notes above.

**Owner: the session on the Mac.** Hudson roadmap steps 3 and 4 (the Swift
binding and the first renderer components) are DONE, so the spike is next. It
needs Swift and a display, which the Linux session does not have. The plan is
to run it in one scratch app together with the appearance experiments: which
elements get a translucent material, and the sidebar as a panel that slides
over the main screen.

- Do the spike in a scratch app, not in the Nostromo apps. Throw it away.
- Budget a day or two. If it is running long, that is a finding: stop and
  write it up.
- Write the result into this file as a `## Spike result` section: each of the
  four parts as passed, failed or not attempted, with what was seen, and a
  one-line verdict against the gate. Then change the status line above.
- Also record what the "What was not checked" list at the end turned up,
  the renderer's code quality above all.
- Do not start adopting A2UI in NostromoKit or the daemon in the same change.
  The verdict comes first.

**Nothing else waits on this.** The Rust side (`hudson-core`, the daemon) has
no work that depends on the answer until the verdict is in. The piece least
understood is Maisie's: compiling its derived components to A2UI on the
server. That is not part of this spike and does not block the Nostromo
decision.

## The proposal in one paragraph

Do not design a content vocabulary for Hudson. A Hudson pane holds one A2UI
surface: Hudson decides where the pane is and what may happen to it, A2UI
says what is in it. Use that for composed content (cards, lists, forms).
Keep document content (code, diffs, conversations, terminals) as native
panes for now. Spike with A2UI's SwiftUI renderer before committing. (Done
on 2026-11-30: adopted. See "Spike result".)

A2UI v1.0 is marked current in its repository, is Apache 2.0, has SwiftUI
packages for iOS 17 and macOS 14 (NostromoKit's own minimums) and React, Lit,
Angular and Flutter renderers, and removed theming from the protocol, so
appearance would be ours.

## Nostromo's pane content today

`PaneContentWire` (`src/ipc/protocol.rs`, mirrored in
`Shared/NostromoKit/Sources/NostromoKit/Wire/PaneLayout.swift`) has eleven
kinds.

| Kind | What it is | Under the proposal |
| --- | --- | --- |
| `text` | Plain, markdown or mono text | A2UI basic `Text`, if its markdown handling is good enough. Trivial either way |
| `loading` | "I am refreshing this pane" | Not content at all: a state of the pane. Belongs to Hudson's pane, not to A2UI |
| `error` | A fetch failed | The same: pane state |
| `json_snapshot` | A JSON value drawn generically | The clearest win. This is "the agent has structured data and no view for it", which is what a described interface is for |
| `pr_list` | The review queue rows | Composed: `List` of a custom row component. A fair first target |
| `document` | Banners, actions and markdown blocks (Huey's report, context) | Mostly composed: banners and actions map to `Card` and `Button`; the body is long markdown |
| `ticket` | A ticket's sections and comments | Composed, with long text in it |
| `pr_conversation` | Description and threaded review comments, as pre-parsed markdown blocks | Document. Long, threaded, anchored by comment id |
| `code` | A file at a revision, line-addressable | Document. Stays native |
| `diff` | Per file, hunk and line, with a large-diff gate | Document. Stays native |
| `terminal` | A placeholder; the bytes never travel this way | Native, always |

Things to notice:

- **Anchors and emphasis.** `nostromo.show` sends an anchor (a line, a
  comment, a section, a queue row) and emphasis ranges beside the content,
  and the client decides whether that means scrolling. A2UI has nothing
  like it. For document panes that is most of the value. (Written before
  the spike as the main reason they stay native. The spike found an anchor
  can be expressed as a data path; the reason that held up is text selection
  across lines. See "Spike result".)
- **Content is fetched by the daemon and bound to a pane** (`source` plus
  `params` in the pane registry), so it repaints with no agent turn and
  survives a restart. A2UI's data model with `updateDataModel` fits that:
  the daemon would be the "agent" side of the protocol for a bound pane.
- **`json_snapshot` and Fred's, Teri's and Mother's native surfaces** are
  where a described interface would let an agent show something new
  without a client release. That is the product reason to do this at all.

## Maisie's dashboard today

Maisie already describes components as data
(`packages/shared/src/component.ts`, `component-registry-data.ts`): a typed
input, declared props, and for derived components a render tree in its own
expression language.

| Maisie | Count | A2UI basic catalog |
| --- | --- | --- |
| Layout: `stack`, `row`, `grid`, `overlay`, `scroll`, `card`, `spacer` | 7 | `Column`, `Row`, `List`, `Card`, `Divider`. `grid` and `overlay` have no direct equivalent |
| Plain values: `text`, `number`, `boolean`, `bytes`, `timestamp`, `duration`, `temperature`, `url`, `json` | 9 | `Text` with the catalog's formatting functions (`formatNumber`, `formatDate`), or a custom function per unit |
| Media: `image` | 1 | `Image` |
| Controls: `toggle`, `button` | 2 | `CheckBox`, `Button`, with an action back to the agent |
| Instruments: `percentage`, `status`, `signal`, `gauge`, `progress` | 5 | None. A small custom catalog |

So roughly: seventeen of twenty-four map onto the basic catalog, five need
a custom catalog of instruments, and two layout primitives need thought.

What changes for Maisie:

- **The React renderer of its own goes away** in favour of A2UI's, on web
  and on a native client. That is the point of the native move.
- **Derived components** would be compiled from Maisie's render trees to
  A2UI component lists on the server. Maisie keeps its type checking and
  its authoring tools; A2UI is the output format. This is the largest piece
  of work and the least understood.
- **Live updates** (an MQTT topic fires, the card refetches) become
  `updateDataModel` on the card's surface.
- **The `ui` surface of `PluginAction`** still describes a section and a
  topic. Nothing about the three-surfaces rule changes.

## What Hudson would add around a surface

A2UI has no notion of these, so they stay Hudson's and the hosts':

- **Where the surface is.** A2UI says nothing about placement. That is the
  pane tree and the placement engine, already built.
- **Pane state.** Loading, error, stale, and "painted since start", which
  Nostromo tracks today outside the content.
- **Audience.** A wall display in a shared room must not get a surface
  marked personal. A2UI has no sensitivity on a surface or a component.
- **Human-only actions.** A2UI can require a user gesture for a function
  and bar a function from the renderer side. It has no "this needs a
  person's explicit confirmation". Approvals stay ours, and stay out of
  A2UI entirely: an approval card must never be a thing an agent composes.
- **What was actually drawn.** A2UI reports errors, not success. Hudson's
  rendered-shape reports already cover panes; extending them to "this
  surface rendered" is the natural next part of observe.

## The spike

This is the spike as planned, kept for the record. It ran on 2026-11-30; the
result is under "Spike result".

It needs only the A2UI repository's Swift packages and a
scratch app.

1. **A composed card.** One Maisie-style card (say network status: a few
   typed values, a status dot, a gauge) from the basic catalog plus one
   custom component, with the data model updated on a timer.
   - Does it look native, with our type and colours, and no A2UI styling
     to fight?
   - How much code is one custom component?
   - Does a data update repaint only what changed?
2. **The review queue.** `pr_list` as a `List` of a custom row, with thirty
   rows and a tap action that comes back as an A2UI action.
3. **One document pane.** `pr_conversation` or a `code` file as a custom
   component, at realistic size (a few thousand lines).
   - Is it usable at all through a JSON data model?
   - Can an anchor ("scroll to this line") be expressed, even awkwardly?
4. **Hosting.** The Mac app is AppKit. Put the SwiftUI surface in an
   `NSHostingView` inside a real pane and check focus, scrolling and
   resizing against a neighbouring AppKit pane.

The gate these answer is under "Decision" above.

## Spike result

Run on 2026-11-30, macOS 27.2.1, Xcode 27.2, Swift 6.4.2. Scratch app at
`~/Code/hudson-scratch` (a local throwaway; not published). A2UI pinned at
`v0.12.0+swift`, `0c08d86`, protocol v1.0; renderer used: the official
`A2UISwiftUI` with `BasicCatalogSwiftUI`, unmodified. Hudson at `959a118`
by the end (it started at `a9c1379`). The same scratch app carried the
appearance and sidebar experiments; the time was not tracked per part.

Each part was judged by Hammer at the screen. Numbers marked "headless" were
measured by the scratch app's self-check, not seen on screen.

| Part | Result | What was seen |
| --- | --- | --- |
| 1. Composed card | passed, with a styling caveat | Look: "a little off", not polished. The renderer brings its own grey card with a shadow, its own bordered text field and its own button. Custom components: Gauge 23 lines, StatusDot 21 (non-blank, schema included). Repaint with render counters on: the value that changes each second repainted once per tick (60 after a minute); the three unchanged values stayed at 7 and did not grow. Whole-model replacement gave the same counts. Two gaps: the 7 (not 1) is unexplained, and the gauge had no counter. Text field: keys arrive, Tab behaves. |
| 2. Review queue | passed | Row component 51 lines against a native row of 12 (it does more: two glyphs, unread dot, selection, tap). Scrolling smooth at 30 and at 300 rows. A click highlights the row, clears its dot and sends `open_pr`; it felt instant. Headless round trip about 80 to 100 ms in process at 30 rows. |
| 3. Document pane | passed for display, failed for selection | 3,000 lines: 92,943 B payload, processing in the tens of ms (headless). Scrolling fast; the three anchors jump and highlight, expressed as a data path. Text cannot be selected across lines, so nothing can be copied: the component is a list of text rows, and that is what a list of rows can do. |
| 4. Hosting | passed | Keys go to the pane that was clicked (A2UI text field, terminal, back). A hidden tab's text field receives nothing. Scrolling never chains into a neighbouring pane, either way. In an AppKit-hosted window, dragging dividers to the extremes: the surface fills its width, nothing blank or clipped, live updates continue without the pane flickering. |

**Verdict against the gate** (adopt if 1, 2 and 4 are straightforward):
**adopt**, with the official renderer. Hammer confirmed this on 2026-11-30.
Parts 2 and 4 passed outright. Part 1 passed on behaviour, and its first
question ("no A2UI styling to fight?") was answered no: there is styling to
fight, so adoption includes restyling work (below). Part 1 also leaves two
repaint gaps open: the unexplained 7, and the gauge was not counted. All of
this was judged in Dark appearance only; Light was not looked at.

The "Rejected if" clause (a custom component is as much work as a native
pane) was not triggered. The row component is 51 lines against a native row
of 12, but it does more than the native row and it is the only per-kind code:
the list, scrolling, selection state and the action round trip came from the
renderer. That is a judgement from one component, not a measurement.

### What follows from it

- **Documents and code keep a native text view.** Part 3 confirms decision 2:
  A2UI's own text components are not for documents. What changed is the
  wording: an A2UI custom component whose implementation IS the native text
  view would be acceptable as a way to deliver a document, since payload,
  speed and anchors were fine. Whether that is worth doing is open.
- **Styling is real work, and it is not sized here.** The card and the
  button each have a replaceable style (`a2uiCardStyle`, `a2uiButtonStyle`).
  The text field has no such hook. The protocol has no theming; the Swift
  renderer reads one value, a primary colour, from a surface's theme data,
  and the basic catalog defines no theme schema (read in code). Expect to
  supply our own styles for card and button and to wrap or replace the text
  field. How much work that is was not estimated.
- **Resending the whole model cost no extra repaints on the card.** Seen on
  screen with the counters, on part 1's card only: the same counts in both
  modes, including the unexplained 7. The gauge was not counted and the
  queue was not tested this way.
- **Per-row state belongs on the row.** The scratch app put a "selected"
  boolean on each row. This was a design choice made from reading the
  renderer (a single "selected" value read by every row would change every
  row's properties on each click); the alternative was not built or
  measured.
- **Review notes not answered by the spike.** Note 1 asked for trust rules
  before the verdict; the verdict was taken without them and they are now
  the first item for the adoption design. Note 7 asked for the flat spec
  claims in this file to be confirmed or qualified: the spike confirmed
  only what is stated in this section, and the rest stay "per the README".
  Note 8 (the cost of our own renderer) was not needed, since the official
  renderer was used.

### Found on the way, in Hudson

Three defects in Hudson's SwiftUI containers were found by hand in the same
scratch app and fixed in Hudson, in two pull requests: a hidden tab kept the
keyboard, and the selected-tab highlight ran under the title bar (both in
Hudson #17); and a tab took a click only on its label (Hudson #18). A host's platform-view pane must
give up the keyboard when Hudson tells it that it is no longer frontmost,
and take it when a selection brings it forward; the scratch app's terminal
pane does this.

### What the "What was not checked" list turned up

- Renderer code quality: `A2UISwiftUI` is 1,150 lines and the basic catalog
  4,444 (18 components); 110 Swift test files. Each node is observed on its
  own, and a property update fires only when the resolved properties differ
  (read in code; the on-screen counts are consistent with it but do not
  prove it). Styling is hard-coded apart from the two style hooks.
- Basic catalog schema: read at `catalogs/basic/v1/catalog.json` in the
  pinned checkout. The Swift types are generated from it and match.
- Rust emitting A2UI: not attempted.
- Project website: not attempted.
- Not judged: Light appearance, and the review-notes points on trust rules,
  state replay and vocabulary ("surface"). Those are for adoption design, not
  the spike.

## What was not checked

This is the list as written before the spike. What the spike did about each
item is under "Spike result".

- The basic catalog's schema file and the JSON schemas (not fetched).
- The quality, completeness and maintenance of the SwiftUI renderer. Its
  README was read; its code was not.
- Whether a Rust host needs more than `serde_json` to emit A2UI. No Rust
  SDK was found; none was looked for hard.
- The project's website, which was unreachable from the session that wrote
  this.
