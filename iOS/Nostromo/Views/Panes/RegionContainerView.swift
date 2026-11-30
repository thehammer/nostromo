// Nostromo iOS — RegionContainerView.swift
//
// Renders a `RegionNode` at regular width (W6 — ios-curated-view-parity,
// D3/D6): the daemon's splits as real, simultaneously-visible regions, in
// the daemon's directions, proportioned by the daemon's ratios. iOS has
// never rendered a split before this — W5 flattens the whole tree into one
// strip, which is the right answer at phone width and is what the app has
// always done. An iPad in landscape can hold two surfaces at once, and
// "read the acceptance criterion and the diff at the same time" is the
// specific act a phone cannot perform.
//
// Recursive, so nesting is real nesting: a `.split` whose child is a
// `.split` produces regions within regions, and a `.tabbed` whose tab
// content is a region produces a region within a tab. The obvious shortcut
// — walking to depth one and treating everything below as a leaf —
// produces a plausible-looking layout that silently loses panes.
//
// The drawing itself lives in Hudson (`HudsonSwiftUI.RegionContainer`); this
// file is the host's thin wrapper: it keeps the type name and initializer the
// app's callers use and adapts `FocusRegionState` into Hudson's
// `RegionSelection`. The rationale below is host knowledge and stays here.
//
// This view computes NO layout proportion of its own. Every fraction it
// divides space by comes from `RegionNode.split`'s `shares`, which
// `layoutPlan` already normalised (one per child, strictly positive,
// summing to 1) — the layout DECISION is a pure function tested by
// `LayoutPlanTests` with no device and no simulator, and this file's job is
// to obey it. That division of labour is the only defence this wedge has:
// the iOS test target (L5, docs/ios-verification.md) is scoped to behaviour
// that needs an iOS process, and layout and rendering are not that.
//
// D6 — THE DIVIDER IS A SEPARATOR, NOT A HANDLE. There is deliberately no
// drag gesture, no grab affordance, no hover or press feedback, no
// collapse/expand, and no locally persisted ratio. A visible divider
// between two regions is an obvious thing to try to drag, so the reason is
// recorded here rather than left to be rediscovered: macOS's
// ratio-persistence machinery (`clearSavedRatios`, the
// `nostromo.dynlayout.<tag>.<path>` defaults keys, and the split-signature
// classifier) is the hairiest part of the macOS layout code, and the parent
// PRD flagged it as a hazard that silently eats the operator's dragged
// layout when tabs churn. Deferring the gesture keeps the layout decision a
// pure function of (tree, width class), which is what makes it testable
// without a device. Adding the gesture later is additive — honouring the
// daemon's ratios is its prerequisite either way — and should not be
// attempted without first reading what macOS's `clearSavedRatios` had to do.
import SwiftUI
import NostromoKit
import HudsonSwiftUI

struct RegionContainerView<Surface: View>: View {

    let node: RegionNode
    /// This focus's region state, read for each region's own frontmost tab
    /// and unread marks. Passed down as a value rather than re-read per
    /// region — it lives in `DaemonStore`, never in view `@State`, which is
    /// exactly why it survives the width-class change that destroys this
    /// whole view hierarchy. Hudson's selection closures read this value
    /// during `body`; the parent rebuilds this view when the store's state
    /// changes, which is what refreshes the containers.
    let region: FocusRegionState
    /// Per-pane current content version, for the unread predicate.
    let contentVersion: [String: Int]
    /// The frontmost pane's `PaneAddress.reason` — the caption under a
    /// region's strip, identical to the compact presentation's.
    let reason: (String) -> String?
    let onSelect: (_ regionPath: String, _ paneId: String) -> Void
    /// Builds one pane's surface. The SAME builder the compact presentation
    /// uses: no renderer differs between widths.
    let surface: (String) -> Surface

    var body: some View {
        RegionContainer(node: node, selection: selection, pane: surface)
    }

    private var selection: RegionSelection {
        let region = region
        let contentVersion = contentVersion
        return RegionSelection(
            frontmost: { path, available in
                region.frontmostPane(for: path, available: available, fallback: available.first ?? "")
            },
            isUnread: { path, paneId in
                region.isUnread(paneId: paneId, regionPath: path, contentVersion: contentVersion[paneId] ?? 0)
            },
            caption: reason,
            select: onSelect
        )
    }
}

// MARK: - Previews
//
// D7: there is deliberately NO runtime override, debug menu, or launch
// argument for previewing the regular layout on a phone. A phone never
// presents the regular layout — that's the spec, and a demo affordance would
// be a second branch, which is exactly the accumulation the PRD names as the
// revisit condition for this whole design. The real check that the regular
// layout is right is `LayoutPlanTests`, which runs with no device at all;
// these previews are a development convenience for looking at the arrangement
// on the way past, nothing more.

#Preview("Two tabbed regions, 60/40") {
    let tree = PaneTree.split(
        direction: .horizontal,
        children: [
            .tabs(children: [.leaf(paneId: "repl"), .leaf(paneId: "queue")],
                  labels: ["Repl", "Queue"], active: 0, region: nil),
            .tabs(children: [.leaf(paneId: "diff"), .leaf(paneId: "file")],
                  labels: ["Diff", "File"], active: 0, region: nil),
        ],
        ratios: [0.6, 0.4]
    )
    guard case .regions(let node) = layoutPlan(tree: tree, width: .regular) else {
        return AnyView(Text("no regions"))
    }
    return AnyView(
        RegionContainerView(
            node:           node,
            region:         FocusRegionState(),
            contentVersion: [:],
            reason:         { _ in "shown because the acceptance criterion names it" },
            onSelect:       { _, _ in },
            surface:        { paneId in
                Text(paneId)
                    .font(.system(size: 13, design: .monospaced))
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .background(Color.secondary.opacity(0.08))
            }
        )
        .environment(\.nostromoWidthClass, .regular)
        .environment(\.horizontalSizeClass, .regular)
    )
}

#Preview("Nested split inside a split") {
    let tree = PaneTree.split(
        direction: .vertical,
        children: [
            .split(direction: .horizontal,
                   children: [.leaf(paneId: "repl"), .leaf(paneId: "diff")],
                   ratios: [0.5, 0.5]),
            .leaf(paneId: "queue"),
        ],
        ratios: [0.7, 0.3]
    )
    guard case .regions(let node) = layoutPlan(tree: tree, width: .regular) else {
        return AnyView(Text("no regions"))
    }
    return AnyView(
        RegionContainerView(
            node:           node,
            region:         FocusRegionState(),
            contentVersion: [:],
            reason:         { _ in nil },
            onSelect:       { _, _ in },
            surface:        { paneId in
                Text(paneId)
                    .font(.system(size: 13, design: .monospaced))
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .background(Color.secondary.opacity(0.08))
            }
        )
        .environment(\.nostromoWidthClass, .regular)
        .environment(\.horizontalSizeClass, .regular)
    )
}
