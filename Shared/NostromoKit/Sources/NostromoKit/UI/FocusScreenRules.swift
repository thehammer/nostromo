// NostromoKit — FocusScreenRules.swift
//
// Small pure rules for the one focus screen (docs/prds/one-focus-screen.md). Foundation only:
// NostromoKit builds for watchOS.

import Foundation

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

/// Whether the conversation scrolls to the end when its view appears (and on the next main-queue turn
/// after). The reader's place comes first: a saved place that is waiting to be restored, or was just
/// restored, is never overridden by an end-scroll; a finger on the transcript never is either.
public enum AppearScroll {
    public static func scrollsToEnd(restorePendingOrJustRan: Bool, wasFollowing: Bool, fingerDown: Bool) -> Bool {
        wasFollowing && !restorePendingOrJustRan && !fingerDown
    }
}
