# Hudson, the Swift half: hand-off

**Status:** hand-off, 2026-11-29. Written at the end of a Linux session that
could not build Swift, for a session on a Mac to pick up.

This is step 3 of Hudson's roadmap (`docs/design.md` in
[thehammer/hudson](https://github.com/thehammer/hudson)). The generic side of
this plan, with nothing about Nostromo in it, is Hudson's `docs/bindings.md`.
Read that first; this file is what only Nostromo can say.

## Where things stand

Hudson is the display layer being extracted from Nostromo, one piece at a
time, with Nostromo at parity after each step. The Rust half is done and
merged:

| Piece | Hudson | Nostromo runs on it since |
| --- | --- | --- |
| Pane tree, mutations, layout rules | `hudson-core::{tree, rules}` | #557 |
| Placement into regions (`nostromo.show`) | `hudson-core::placement` | #567 |
| Hand-written layouts (`layouts/*.yaml`) | `hudson-core::layout` | #570 |
| Rendered-shape reports (`get_render_state`) | `hudson-core::observe` | #575 |
| Shared fixtures | `fixtures/` | (the Swift work is their first reader) |

The pattern each step followed, which this one should too:

1. **Parity first.** Move code that already runs in production; no behaviour
   change; existing tests pass unmodified, or with a mechanical change that
   the PR names.
2. **Nostromo keeps an edge.** Old names are re-exported or type-aliased so
   call sites do not churn. Hudson learns none of Nostromo's words.
3. **Companion PRs.** Hudson first, merged with a **merge commit** (not a
   squash) so the commit Nostromo pins stays on Hudson's `main`. Then the
   Nostromo PR, squash-merged as usual.
4. **Generalise second,** in its own commit, with any behaviour change named.

## What moves

Everything below is in `Shared/NostromoKit/Sources/NostromoKit/`.

### The tree: `Wire/PaneLayout.swift`, lines 1 to about 104

`SplitDirection` and `PaneTree` (with `paneIds` and the `Decodable`
conformance). The rest of that file is pane *content* (`PaneContentWire` and
its payloads) and stays in Nostromo: content is Hudson's step 5.

Three things about the current Swift type differ from Hudson's model, and
each is a decision to make before moving it:

| Today in NostromoKit | In Hudson's model | What to do |
| --- | --- | --- |
| `.tabs(children:labels:active:)` has **no `region`**; the decoder ignores the key | A tabs node may carry `region` | Add it in Hudson's Swift type. The fixtures have regions, and a type that cannot hold one cannot be checked against them. This changes the case's shape: 38 uses of `.tabs(` in 18 Swift files need a mechanical update |
| `ratios` is `[Double]` | Ratios are 32-bit | Keep `[Double]` in the API (the renderers do `CGFloat` maths with it) and compare against fixtures after narrowing to `Float`. See "Ratios" below |
| `replLeaf` is a static on the type | Hudson knows no pane by name | Stays in Nostromo as an extension, as `PaneTree::repl_leaf()` did on the Rust side (7 uses) |

Two behaviours to keep:

- **An unknown `kind` never throws.** The decoder degrades to the node's
  first child, else a leaf named `unknown`. A whole `focus_layout` frame must
  not become undecodable because of one node from a newer daemon. Hudson's
  `docs/bindings.md` lists this as a renderer rule; the Rust core is strict
  because a host is the one writing trees.
- **It is `Decodable` only.** The clients never encode a tree. Nothing needs
  an encoder yet.

The file also declares an `os.Logger` (`wireLog`). Hudson's Swift package
should not log; if the tree decoder uses it, return or collect the complaint
and let NostromoKit log it.

### The layout decisions: `Layout/`

| File | Lines | Moves? |
| --- | --- | --- |
| `RegionPath.swift` | 28 | Yes, as is. Pure path arithmetic |
| `WidthClass.swift` | 51 | Yes, as is |
| `LayoutChangeClassifier.swift` | 167 | Yes. Pure `(old, new) -> LayoutChange` |
| `LayoutPlan.swift` | 439 | Mostly. `LayoutPlan`, `RegionNode`, `LayoutRegions` are generic. `layoutPlan(...)` takes `[String: PaneContentWire]`, which is only read for tab labels |
| `TabPlan.swift` | 88 | Partly. It special-cases `"repl"` (always first, its own label) and reads `PaneContentWire` for fallback labels |
| `FocusRegionState.swift` | 352 | Decide. Frontmost-pane-per-region is layout; unread marks and scroll-restore keys are content state. It could move whole, or split |

The two that need generalising (`LayoutPlan`, `TabPlan`) should take what
they need as parameters: the anchor's pane id, and a `(paneId) -> String?`
label lookup in place of the content dictionary. NostromoKit then keeps thin
wrappers with today's signatures, so `LayoutPlanTests` and `TabPlanTests`
(which are the substantive deliverable of the iOS layout work, see the
header of `LayoutPlan.swift`) keep passing unmodified. Do the move at parity
first and the generalising second if that is easier to review.

Tests to keep green throughout, all in
`Shared/NostromoKit/Tests/NostromoKitTests/`: `LayoutPlanTests`,
`TabPlanTests`, `WidthClassTests`, `LayoutChangeClassifierTests`,
`FocusRegionStateTests`, and the tree cases in `PaneContentWireTests`.

## How NostromoKit will depend on it

- `Shared/NostromoKit/Package.swift` (tools 5.9, iOS 17, macOS 14) gains a
  dependency on Hudson by URL, pinned by `revision:`. Both Xcode projects
  consume NostromoKit as a local package, so they pick Hudson up through it;
  expect `Package.resolved` changes there.
- SwiftPM needs `Package.swift` at the **root** of the Hudson repository for
  a URL dependency. It can sit beside `Cargo.toml`; see Hudson's
  `docs/bindings.md` for the layout.
- NostromoKit re-exports under the old names (`public typealias PaneTree =
  Hudson.Tree`, and so on), so the 30 Swift files that mention `PaneTree`
  change only where the `.tabs` case's shape forces it.

## Ratios

The daemon serialises ratios as 32-bit floats in their shortest form (`0.6`,
`0.33333334`). Swift decodes a JSON number into `Double` by reading the
text, so `0.6` becomes the `Double` nearest 0.6, which is not the `Double`
you get by widening the `Float` 0.6. That is harmless for layout and it is
what the app does today. It matters only when comparing with the fixtures:
compare `Float(ratio)` on both sides, never the `Double`s and never text.

## Acceptance

- Hudson's Swift package decodes every tree in `fixtures/trees.json` and
  lists its pane ids in the order the file gives, in a test that runs with
  plain `swift test`.
- `make kit-test` passes with no test modified, apart from mechanical
  changes the PR names.
- `make mac` builds; CI's Mac shards, NostromoKit tests and the iOS
  simulator build are green.
- The wire is unchanged: nothing on the Rust side moves in this step.

## CI and local checks

- NostromoKit's tests are `swift test --package-path Shared/NostromoKit`
  (`make kit-test`): pure value types, no simulator.
- Nostromo's CI detects changed paths and runs the Swift jobs (Mac shards,
  NostromoKit, iOS simulator build) only when Swift changed. This step will
  be the first Hudson-related PR to exercise them for real.
- Hudson's CI has one job, Rust on Ubuntu. Its Swift package needs a job of
  its own. A Foundation-only package also builds on Linux, which is cheaper
  than a macOS runner, if the package avoids Apple-only imports (`os`,
  `SwiftUI`).

## Things learned on the way

- **Hudson is public.** No Nostromo, agent, machine, repository or employer
  names in its code, comments, docs, fixtures or PR text. Its `CLAUDE.md`
  says the same. Nostromo's own PRs may say whatever they need to.
- **Nostromo's branch after a squash merge.** A branch whose PR was
  squash-merged cannot be fast-forwarded onto `main`. Starting a new branch
  per PR avoids the problem entirely.
- **The authored-PR test rig** used to call the engine settled too early
  under load (#571 fixed it). If a Rust test in `tests/authored_prs*.rs`
  fails once and passes on re-run, that is no longer the expected
  explanation.
- **After this step:** the split and tab containers (step 4), which is where
  design tokens and the translucent-chrome surface come in. The decision
  taken was to wait for step 4 for those, not to add them in Nostromo first.

## After steps 3 and 4: the A2UI spike

Next for the Mac session is a short throwaway spike that decides how pane
content travels. The decision, the four parts of the spike, the gate and where
to write the result are in
[hudson-content-a2ui.md](hudson-content-a2ui.md).
