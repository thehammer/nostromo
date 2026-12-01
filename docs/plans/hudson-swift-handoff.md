# Hudson, the Swift half: hand-off

**Status:** step 3 is done on both sides (nostromo #589, #594) and step 4 is
done on both sides (Hudson's split decisions and SwiftUI containers; nostromo
#596). Hudson's Swift package is merged
(`abec8e0d495c5d6ee0481ebcf878246a494c0e9e`, a merge commit on its `main`) for
step 3; NostromoKit depends on it by URL pinned to a revision. This file began
as a hand-off written on a Linux box without a Swift compiler; the tables below
have been corrected against what the compiler and the code actually showed.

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
| Swift tree and layout decisions | Hudson's Swift package (`Tree`, `layoutPlan`, `TabPlan`, ...) | `hudson-swift-adopt` |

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

## What moved (as built)

- **Commit 1, the tree.** `Wire/PaneLayout.swift` now has
  `typealias PaneTree = Hudson.Tree`, `typealias SplitDirection =
  Hudson.Direction` and `extension PaneTree { static let replLeaf }`. The
  local enum, `paneIds` and decoder are gone; `wireLog` and all pane content
  stayed. Not `@_exported import Hudson`: it would clash with the wrappers.
- **Commit 2, the decisions.** `RegionPath`, `WidthClass`,
  `LayoutChangeClassifier` (files deleted) and the types of `LayoutPlan.swift`
  are type-aliases of Hudson's. `layoutPlan(tree:width:content:)` and
  `TabPlan.build(tree:content:)` remain as wrappers passing `anchor: "repl"`
  and a caption closure over `TabPlan.fallbackLabel`, which stays because it
  is the host's knowledge of its own content kinds. `FocusRegionState.swift`
  stays whole: unread marks and scroll-restore keys are content state. Inside
  NostromoKit the local `TabPlan` shadows Hudson's; Hudson's is
  `Hudson.TabPlan`.
- **`.tabs(` reality.** The case gained `region:`. Sites that changed: the
  patterns in `Layout/` and `PaneLayout.swift`, 4 test helpers and 8
  constructions in `DaemonStoreTests`, and the iOS `RegionContainerView`
  preview. The macOS module's own shadow `PaneTree`,
  `SplitDirection`, `LayoutChange` and `LayoutChangeClassifier` are gone (PR
  `macos-drop-shadow-pane-tree`): the macOS app uses the Kit's types (Hudson's
  `Tree`), and its `.tabs(` patterns gained the fourth field (`_`) and
  constructions `region: nil`.
- **Unknown `kind`** is Hudson's now: first child, else leaf `unknown`.
  Hudson decodes only the FIRST child, so a malformed sibling no longer loses
  it (a tiny widening). `Decodable` only, as before.
- **Resolution.** The macOS project's `Package.resolved` gained the `hudson`
  pin. The iOS project has none; NostromoKit's own `Package.resolved` is not
  committed (it never was).

## What moves (original plan, kept for reference)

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

## Step 4 (as built)

Pinned revision: Hudson `a9c1379df5e92b95f406a8ee3ee11b34879761f1`, a merge
commit on its `main`. `NostromoKit` now also depends on the `HudsonSwiftUI`
product.

- **Mac.** `PaneRenderPlan`, `RatioSolver`, `RatioPersistencePolicy` and
  `RatioApplicationAudit` are deleted from `macOS/Nostromo/UI/`. The same
  names survive as public typealiases to `Hudson.*` in NostromoKit
  (`Layout/SplitDecisions.swift`), and as internal typealiases in
  `macOS/Nostromo/UI/HudsonSplitAliases.swift`, compiled into both the app and
  `NostromoTests` so the test files did not change.
- **iOS.** `RegionContainerView` and `TabStripView` keep their names and
  initializers and are thin wrappers over `HudsonSwiftUI.RegionContainer` and
  `HudsonSwiftUI.TabStrip`. `RegionContainerView` builds a `RegionSelection`
  from `FocusRegionState` (frontmost, unread), with `reason` as the caption
  and `onSelect` as select. No `ContainerStyle` is passed: the defaults are the
  values the iOS code used. The D6/D7 rationale stays in the wrapper's header.
- **One deliberate difference.** `SplitExtents` falls back to an equal division
  over the number of regions, where the old iOS code divided by the number of
  shares. They agree whenever there is one share per region, which
  `layoutPlan` guarantees.
- **Policy checks rewritten.** Three iOS view policy checks in
  `tests/ios_policy/test_ios_view_policy.py` were rewritten because their
  subject moved to Hudson (no layout fraction in `RegionContainerView`, one
  shared tab strip, unread dot). Hudson does not yet pin two of those
  invariants with a test of its own (the unread dot toggled by opacity rather
  than inserted; one strip for both widths). That is a follow-up for the
  Hudson repository, not this PR.
- **Not checked by CI.** An iPad (or iPad Simulator) in landscape drawing the
  same splits, dividers, strip, unread dot and caption, and keeping scroll
  position across tab switches, is checked by eye after merge.

### Re-pin to 959a118

- Hudson is now pinned at merge commit `959a118` (was `a9c1379`). It brings #16: the unread-dot
  and one-strip invariants are pinned by Hudson's own tests, so the two "follow-up for the Hudson
  repository" items above are done. #17: `isFrontmostPane` (false on hidden tabs), hidden tab
  content is `.disabled`, and the selected tab's highlight stays out of the safe area. #18: the
  whole tab is the hit area.
- No Nostromo pane inside a `RegionContainer` is backed by a UIKit view, so no pane reads
  `isFrontmostPane` yet. The iOS policy suite now requires the first UIKit-backed view to read it
  (or be allowlisted as not-a-pane).
- The compact iPhone strip is the host's own `ZStack` (`DynamicFocusView.tabbedContent`), not
  `RegionContainer`, so #17 does not touch it. Nothing holds the keyboard after a selection on
  either path; that is a known gap, not addressed here.

## What is next

The scratch-app spike on how pane content travels (A2UI), run together with
the appearance experiments; then Hudson roadmap step 5 (content and ask) once
the verdict is in. The decision, the four parts of the spike, the gate and
where to write the result are in
[hudson-content-a2ui.md](hudson-content-a2ui.md).
