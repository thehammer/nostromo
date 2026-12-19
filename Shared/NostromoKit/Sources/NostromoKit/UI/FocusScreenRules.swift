// NostromoKit — FocusScreenRules.swift
//
// Small pure rules for the one focus screen (docs/prds/one-focus-screen.md). Foundation only:
// NostromoKit builds for watchOS.

import Foundation
import CoreGraphics

/// What a reader may do with a conversation's text on the phone, by who hosts the focus (decision 24).
/// Two names on purpose: the PRD keys two behaviours on the flag and nothing else may key on it.
public enum PairedMachineReads {
    /// Replies may be selected and copied: always on another Mac's focus; on a paired-machine focus
    /// only while that machine announced `device_read_safe_v1` and the phone is connected to it.
    public static func mayCopyReplies(hostIsPairedMachine: Bool, pairedReadsAreSafe: Bool) -> Bool {
        !hostIsPairedMachine || pairedReadsAreSafe
    }

    /// Tool rows (and a subagent's row) may expand to what they ran and returned. Same rule.
    public static func mayExpandToolRows(hostIsPairedMachine: Bool, pairedReadsAreSafe: Bool) -> Bool {
        !hostIsPairedMachine || pairedReadsAreSafe
    }
}

/// Where tapping a focus goes. Built-ins never open (decision 4 / criterion 6), `work` and unknown
/// egress open the "Open this focus on <host>" sheet (criterion 4), everything else the focus screen.
public enum FocusEntry: Equatable {
    case focusScreen, workSheet, none

    public static func destination(hostIsPairedMachine: Bool, egress: HostEgress?,
                                   tag: String, agentName: String) -> FocusEntry {
        if isBuiltInFocus(tag: tag, agentName: agentName) { return .none }
        if hostIsPairedMachine { return .focusScreen }
        return egress == .personal ? .focusScreen : .workSheet
    }
}

/// Whether the Chat tab is what he sees. No panes: yes. Compact strip: the compact region's frontmost
/// is "repl". Regions: walked the way Hudson's `RegionContainer` draws them: "repl" is shown only if
/// EVERY tab group on the path from the root to it has the tab that holds it in front (a tab entry may
/// hold a nested split or tab group; hidden tabs stay alive at opacity 0, so only the selection says
/// which one is in front). Anything the walk cannot resolve (no "repl", "repl" more than once, a tab
/// group with no tabs or with two tabs of one id) is "not shown" (fail closed). A recorded selection
/// that names no tab is resolved exactly as the drawing resolves it (the first tab), through the same
/// `FocusRegionState.frontmostPane` call.
public enum FocusChatShown {
    static let chatPaneId = "repl"

    public static func isShown(plan: LayoutPlan?, region: FocusRegionState) -> Bool {
        guard let plan else { return true }
        switch plan {
        case .singleRegion(let entries):
            if entries.count <= 1 { return true }
            return region.frontmostPane(for: FocusRegionState.compactRegion,
                                        available: entries.map(\.paneId), fallback: chatPaneId) == chatPaneId
        case .regions(let root):
            guard replCount(in: root) == 1 else { return false }
            return replIsInFront(in: root, region: region)
        }
    }

    private static func replCount(in node: RegionNode) -> Int {
        switch node {
        case .bare(_, let paneId): return paneId == chatPaneId ? 1 : 0
        case .split(_, let children, _): return children.reduce(0) { $0 + replCount(in: $1) }
        case .tabbed(_, let tabs): return tabs.reduce(0) { $0 + replCount(in: $1.content) }
        }
    }

    /// Precondition: "repl" is under `node` exactly once.
    private static func replIsInFront(in node: RegionNode, region: FocusRegionState) -> Bool {
        switch node {
        case .bare(_, let paneId):
            return paneId == chatPaneId
        case .split(_, let children, _):
            guard let holder = children.first(where: { replCount(in: $0) > 0 }) else { return false }
            return replIsInFront(in: holder, region: region)
        case .tabbed(let path, let tabs):
            let ids = tabs.map(\.entry.paneId)
            guard let holder = tabs.first(where: { replCount(in: $0.content) > 0 }) else { return false }
            let front = region.frontmostPane(for: path, available: ids, fallback: ids.first ?? "")
            guard !front.isEmpty, holder.entry.paneId == front,
                  ids.filter({ $0 == front }).count == 1 else { return false }
            return replIsInFront(in: holder.content, region: region)
        }
    }
}

/// The area the approval card is handed on the focus screen (invariant 10): the chat's own area while
/// Chat is shown, an EMPTY area otherwise. Composes with `ApprovalEndVisibility.cardArea`, never
/// replaces it. Lives in `UI/` (beside `ConversationScroll.cardVisibleArea`) because `Act/`, where
/// `ApprovalEndVisibility` lives, is not touched by this rule's change.
public enum FocusCardArea {
    public static func area(_ chatArea: CGRect, chatShown: Bool) -> CGRect {
        chatShown ? chatArea : .zero
    }
}

/// The PR line: text only as the conversation, when the focus has a PR under review (difference 9);
/// nil while the focus is held, refused, or stays on its Mac.
public enum FocusPRLine {
    public static func text(repo: String?, number: Int?, held: Bool) -> String? {
        guard !held, repo != nil, number != nil else { return nil }
        return FocusPRLabel.secondary(repo: repo, number: number, fallback: nil)
    }
}

/// Whether the conversation scrolls to the end when its view appears (and on the next main-queue turn
/// after). The reader's place comes first: a saved place that is waiting to be restored, or was just
/// restored, is never overridden by an end-scroll; a finger on the transcript never is either.
public enum AppearScroll {
    public static func scrollsToEnd(restorePendingOrJustRan: Bool, wasFollowing: Bool, fingerDown: Bool) -> Bool {
        wasFollowing && !restorePendingOrJustRan && !fingerDown
    }
}
