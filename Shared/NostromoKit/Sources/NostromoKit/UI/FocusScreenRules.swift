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

    /// One tab selection that puts Chat in front.
    public struct Selection: Equatable, Sendable {
        public let regionPath: String
        public let paneId: String
    }

    /// The selections that bring Chat in front: one per tab group on the path to "repl" (the same
    /// walk as `isShown`). Empty when there is no layout, nothing to select, or the walk cannot
    /// resolve "repl" (fail closed: no selection).
    public static func selections(plan: LayoutPlan?) -> [Selection] {
        guard let plan else { return [] }
        switch plan {
        case .singleRegion(let entries):
            guard entries.contains(where: { $0.paneId == chatPaneId }) else { return [] }
            return [Selection(regionPath: FocusRegionState.compactRegion, paneId: chatPaneId)]
        case .regions(let root):
            guard replCount(in: root) == 1 else { return [] }
            return path(to: root)
        }
    }

    private static func path(to node: RegionNode) -> [Selection] {
        switch node {
        case .bare: return []
        case .split(_, let children, _):
            guard let holder = children.first(where: { replCount(in: $0) > 0 }) else { return [] }
            return path(to: holder)
        case .tabbed(let tabbedPath, let tabs):
            guard let holder = tabs.first(where: { replCount(in: $0.content) > 0 }) else { return [] }
            return [Selection(regionPath: tabbedPath, paneId: holder.entry.paneId)] + path(to: holder.content)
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

    /// What a change of the card's area means for the read gate.
    public enum Transition: Equatable {
        /// Chat came back (empty to non-empty): the one-second tap guard restarts.
        case chatCameBack
        /// Chat went away (non-empty to empty): a second not yet up is dropped.
        case interrupted
        /// Nothing the gate cares about.
        case none
    }

    /// A null, infinite or empty area is "no Chat on screen".
    public static func isEmpty(_ area: CGRect) -> Bool {
        area.isNull || area.isInfinite || area.isEmpty
    }

    public static func transition(from old: CGRect, to new: CGRect) -> Transition {
        switch (isEmpty(old), isEmpty(new)) {
        case (true, false):  return .chatCameBack
        case (false, true):  return .interrupted
        default:             return .none
        }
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

/// How he arrived at the focus screen. Only `.queueRow` forces Chat today; slice 3 adds notifications.
public enum FocusArrival: Equatable, Sendable { case sessionsRow, queueRow }

/// Which tab is in front when the focus screen opens (decision 7, criterion 17).
public enum FocusOpenTab {
    static let chatPaneId = "repl"

    /// The pane id to put in front when the screen opens ("repl" is Chat). A stall this phone cannot
    /// answer is not `cardCurrent`: it does not override the last tab.
    public static func initial(cardCurrent: Bool, questionOpen: Bool, arrival: FocusArrival,
                               openedBefore: Bool, lastFront: String?, available: [String]) -> String {
        if cardCurrent || questionOpen || arrival == .queueRow || !openedBefore { return chatPaneId }
        if let lastFront, available.contains(lastFront) { return lastFront }
        return chatPaneId
    }
}

/// Whether an agent's show may move the frontmost tab now (decision 16, invariant 17).
public enum FocusHold {
    public static func holding(composerFocused: Bool, cardCurrent: Bool) -> Bool {
        composerFocused || cardCurrent
    }
}

/// Chat's dot: something arrived on Chat while it was hidden; showing Chat clears it. Holds no text
/// and no ids.
public struct ChatTabDot: Equatable, Sendable {
    public private(set) var shows: Bool

    public init() { shows = false }

    public mutating func arrived(chatShown: Bool) {
        if !chatShown { shows = true }
    }

    public mutating func chatShown() {
        shows = false
    }
}

/// Which status lines are a way back to Chat.
public enum FocusHeaderLink {
    public static func goesToChat(waitingStall: Bool, questionOpen: Bool) -> Bool {
        waitingStall || questionOpen
    }
}

/// The quiet reconnect (criterion 26a): for a few seconds after returning to the app, while the link
/// comes back, the screen does not dim and the box stays with its draft but cannot send.
public enum QuietReconnect {
    /// Show the "Not current" lines and dim: never while the link is coming back quietly from no
    /// connection; otherwise exactly when the screen is not current.
    public static func showsNotCurrent(notCurrent: Bool, reasonIsNoConnection: Bool, quiet: Bool) -> Bool {
        notCurrent && !(reasonIsNoConnection && quiet)
    }

    public enum Footer: Equatable, Sendable { case box, suspendedBox, notice }

    /// `.box` when `availability == .ok`; `.suspendedBox` when it is `.notCurrent` and `quiet`; else
    /// `.notice` (today's line).
    public static func footer(availability: SendAvailability, quiet: Bool) -> Footer {
        switch availability {
        case .ok: return .box
        case .notCurrent: return quiet ? .suspendedBox : .notice
        case .watch, .notAccepted, .focusClosed, .noAct: return .notice
        }
    }
}
