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
/// is "repl". Regions: a region holding "repl" has "repl" frontmost. "repl" absent from every region:
/// no (fail closed).
public enum FocusChatShown {
    public static func isShown(plan: LayoutPlan?, region: FocusRegionState) -> Bool {
        guard let plan else { return true }
        switch plan {
        case .singleRegion(let entries):
            if entries.count <= 1 { return true }
            return region.frontmostPane(for: FocusRegionState.compactRegion,
                                        available: entries.map(\.paneId), fallback: "repl") == "repl"
        case .regions:
            return plan.regions.contains { membership in
                membership.paneIds.contains("repl")
                    && region.frontmostPane(for: membership.path, available: membership.paneIds,
                                            fallback: membership.paneIds.first ?? "") == "repl"
            }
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

/// The PR line: text only when the focus has a PR under review (difference 9), else nil.
public enum FocusPRLine {
    public static func text(repo: String?, number: Int?) -> String? {
        guard repo != nil, number != nil else { return nil }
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
