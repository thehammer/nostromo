// NostromoKit — TabPlan.swift
//
// Flattens a `PaneTree` into the ordered entries the compact (single-strip)
// presentation renders (W5 — ios-curated-view-parity, D1/D2/D3). The
// flattening is Hudson's (`Hudson.TabPlan`); this file supplies Nostromo's
// anchor (`"repl"`, always first) and its label fallbacks, which depend on
// the host's own content kinds.
#if canImport(Hudson)

import Foundation
import Hudson

public typealias TabPlanEntry = Hudson.TabPlanEntry

public enum TabPlan {

    /// The pane that heads the strip regardless of where the tree puts it.
    static let anchorPaneId = "repl"

    /// Flatten `tree` into ordered strip entries (see `Hudson.TabPlan.build`).
    /// `content` is read only for the label fallback (`fallbackLabel`); a pane
    /// with no entry yet still gets a valid label.
    public static func build(tree: PaneTree, content: [String: PaneContentWire]) -> [TabPlanEntry] {
        Hudson.TabPlan.build(
            tree: tree,
            anchor: anchorPaneId,
            caption: { id in fallbackLabel(paneId: id, content: content[id]) }
        )
    }

    /// The pure label-fallback rule (D2): NEVER derived from a pane id or
    /// `paneId.capitalized` — the exact defect this wedge exists to remove.
    /// `"repl"` is a dedicated case (its label, "Repl", coincidentally equals
    /// `"repl".capitalized`, but that's incidental English capitalization,
    /// not a generic scheme — every other case below derives its label from
    /// the pane's *content kind*, never its id).
    public static func fallbackLabel(paneId: String, content: PaneContentWire?) -> String {
        if paneId == "repl" { return "Repl" }
        guard let content else { return "View" }
        switch content {
        case .prList:         return "Queue"
        case .diff:            return "Diff"
        case .code:             return "File"
        case .prConversation:    return "Conversation"
        case .ticket:              return "Ticket"
        case .text, .jsonSnapshot, .describedInterface, .loading, .error, .terminal, .document, .unknown:
            return "View"
        }
    }
}

#endif
