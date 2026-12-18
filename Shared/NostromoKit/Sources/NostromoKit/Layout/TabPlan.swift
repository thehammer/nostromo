// NostromoKit — TabPlan.swift
//
// Flattens a `PaneTree` into the ordered entries the compact (single-strip)
// presentation renders (W5 — ios-curated-view-parity, D1/D2/D3). The
// flattening is Hudson's (`Hudson.TabPlan`); this file supplies Nostromo's
// anchor (`"repl"`, always first) and its label fallbacks, which depend on
// the host's own content kinds.
import Foundation
import Hudson

public typealias TabPlanEntry = Hudson.TabPlanEntry

public enum TabPlan {

    /// The pane that heads the strip regardless of where the tree puts it.
    static let anchorPaneId = "repl"

    /// Flatten `tree` into ordered strip entries (see `Hudson.TabPlan.build`).
    /// `content` is read only for the label fallback (`fallbackLabel`); a pane
    /// with no entry yet still gets a valid label. The `"repl"` pane is always
    /// labelled "Chat", whatever label the tree supplies for it.
    public static func build(tree: PaneTree, content: [String: PaneContentWire]) -> [TabPlanEntry] {
        Hudson.TabPlan.build(
            tree: tree,
            anchor: anchorPaneId,
            caption: { id in fallbackLabel(paneId: id, content: content[id]) }
        ).map(chatLabelled)
    }

    /// `entry` with the "Chat" word when it is the conversation's tab.
    static func chatLabelled(_ entry: TabPlanEntry) -> TabPlanEntry {
        guard entry.paneId == anchorPaneId, entry.label != chatLabel else { return entry }
        return TabPlanEntry(paneId: entry.paneId, label: chatLabel, regionPath: entry.regionPath,
                            tabIndex: entry.tabIndex)
    }

    static let chatLabel = "Chat"

    /// The pure label-fallback rule (D2): NEVER derived from a pane id or
    /// `paneId.capitalized`. `"repl"` is a dedicated case, "Chat" (the PRD's
    /// word for the conversation); every other case derives its label from the
    /// pane's *content kind*, never its id. A pane with no content yet, or a
    /// kind without its own word, is "Pane". Never "Repl", "View" or
    /// "Conversation" (one-focus-screen criterion 3).
    public static func fallbackLabel(paneId: String, content: PaneContentWire?) -> String {
        if paneId == "repl" { return chatLabel }
        guard let content else { return "Pane" }
        switch content {
        case .prList:             return "Queue"
        case .diff:               return "Diff"
        case .code:               return "File"
        case .ticket:             return "Ticket"
        case .prConversation:     return "PR comments"
        case .describedInterface: return "Interface"
        case .terminal:           return "Terminal"
        case .text, .jsonSnapshot, .loading, .error, .document, .unknown:
            return "Pane"
        }
    }
}
