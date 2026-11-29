# Hudson content: mapping Nostromo and Maisie onto A2UI

**Status:** evaluation, 2026-11-29. Companion to Hudson's `docs/content.md`
([thehammer/hudson](https://github.com/thehammer/hudson)), which holds the
generic argument and the recommendation. This file is the part that names
real things: what Nostromo and Maisie actually show, how each would map,
and the spike that would settle it.

Nothing here is decided. The recommendation in Hudson is a proposal.

## The proposal in one paragraph

Do not design a content vocabulary for Hudson. A Hudson pane holds one A2UI
surface: Hudson decides where the pane is and what may happen to it, A2UI
says what is in it. Use that for composed content (cards, lists, forms).
Keep document content (code, diffs, conversations, terminals) as native
panes for now. Spike with A2UI's SwiftUI renderer before committing.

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
  like it. For document panes that is most of the value, which is the main
  reason they stay native.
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

For the session on the Mac, after steps 3 and 4. A day or two, thrown away
afterwards. It needs only the A2UI repository's Swift packages and a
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

**Adopt for composed content** if 1 and 2 are straightforward and 4 has no
surprises. **3 only decides whether documents stay native**, which is what
the proposal assumes anyway.

## What was not checked

- The basic catalog's schema file and the JSON schemas (not fetched).
- The quality, completeness and maintenance of the SwiftUI renderer. Its
  README was read; its code was not.
- Whether a Rust host needs more than `serde_json` to emit A2UI. No Rust
  SDK was found; none was looked for hard.
- The project's website, which was unreachable from the session that wrote
  this.
