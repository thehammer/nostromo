// NostromoKit — MissedUpdatesNotice.swift
//
// What a list says when the daemon reported a `gap` for its topic (W12): frames were not delivered
// to this connection, so the list may be stale until the subscription is made again.

import Foundation

public enum MissedUpdatesNotice {
    /// The line shown above a list whose topic had a `gap`.
    public static let text = "Updates may have been missed. Tap Refresh."

    /// The topics the Mother jobs list follows.
    public static let motherTopics: Set<String> = ["mother_jobs"]
    /// The topics the Perri list follows.
    public static let perriTopics: Set<String> = ["perri"]

    /// Is the notice due for a list that follows `topics`, given the store's `missed` set?
    public static func isDue(for topics: Set<String>, missed: Set<String>) -> Bool {
        !topics.isDisjoint(with: missed)
    }
}

/// The topics a `gap` marked, each with the highest number the gap covered. A full snapshot of a topic with a
/// higher number replaces what the gap lost, so it clears the mark. Pure.
public struct MissedUpdatesMarks: Equatable, Sendable {
    private var gapTo: [String: UInt64] = [:]

    public init() {}

    public var topics: Set<String> { Set(gapTo.keys) }

    /// A daemon restart came with the snapshots that replace the list: nothing to warn of.
    public mutating func noteGap(topic: String, to: UInt64, reason: GapReason) {
        guard reason.mayHaveMissedUpdates else { return }
        gapTo[topic] = max(gapTo[topic] ?? 0, to)
    }

    /// A full-replacement frame of `topic`. One with no number cannot be ordered against the gap, so it leaves the mark.
    public mutating func noteSnapshot(topic: String, seq: UInt64?) {
        guard let seq, let to = gapTo[topic], seq > to else { return }
        gapTo.removeValue(forKey: topic)
    }

    public mutating func reset() { gapTo = [:] }
}
