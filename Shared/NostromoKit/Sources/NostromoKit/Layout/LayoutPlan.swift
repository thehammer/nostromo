// NostromoKit — LayoutPlan.swift
//
// The layout decision (W6 — ios-curated-view-parity, D2/D3) is Hudson's: a
// pure function of `(tree, width)`. This file keeps Nostromo's names for
// Hudson's types and the one wrapper that knows Nostromo's words — the
// anchor pane is `"repl"`, and tab-label fallbacks come from the pane's
// content kind (`TabPlan.fallbackLabel`).
//
// `LayoutPlanTests` and `TabPlanTests` guard the wrappers; Hudson owns copies
// of the layout tests themselves.
import Foundation
import Hudson

public typealias LayoutPlan = Hudson.LayoutPlan
public typealias RegionNode = Hudson.RegionNode
public typealias RegionTab = Hudson.RegionTab
public typealias RegionMembership = Hudson.RegionMembership
public typealias LayoutRegions = Hudson.LayoutRegions
public typealias LayoutChange = Hudson.LayoutChange
public typealias LayoutChangeClassifier = Hudson.LayoutChangeClassifier
public typealias RegionPath = Hudson.RegionPath
public typealias WidthClass = Hudson.WidthClass

/// What to render for a focus at a given width.
///
/// `content` supplies each pane's current `PaneContentWire`, read only for
/// the tab-label fallback (`TabPlan.fallbackLabel`); callers with no pushed
/// content yet get the neutral "View".
public func layoutPlan(
    tree: PaneTree,
    width: WidthClass,
    content: [String: PaneContentWire] = [:]
) -> LayoutPlan {
    let plan = Hudson.layoutPlan(
        tree: tree,
        width: width,
        anchor: TabPlan.anchorPaneId,
        caption: { id in TabPlan.fallbackLabel(paneId: id, content: content[id]) }
    )
    switch plan {
    case .singleRegion(let entries): return .singleRegion(entries.map(TabPlan.chatLabelled))
    case .regions(let node):         return .regions(chatLabelled(node))
    }
}

private func chatLabelled(_ node: RegionNode) -> RegionNode {
    switch node {
    case .split(let direction, let children, let shares):
        return .split(direction: direction, children: children.map(chatLabelled), shares: shares)
    case .tabbed(let path, let tabs):
        return .tabbed(path: path, tabs: tabs.map {
            RegionTab(entry: TabPlan.chatLabelled($0.entry), content: chatLabelled($0.content))
        })
    case .bare:
        return node
    }
}
