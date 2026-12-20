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

/// Which topics may have missed updates, and when the next full snapshot makes the mark moot. Pure.
///
/// A `gap` says frames up to `to` were not delivered. A topic whose frame replaces its list whole
/// (`mother_jobs`, `perri_state`) is current again once such a frame numbered above `to` has been applied,
/// so the mark clears without a Refresh. A frame with no number, an older one, or one of another type or
/// host proves nothing and never clears it. A daemon restart never marks: the snapshots that came with it
/// replaced the lists.
public struct MissedUpdatesMarks: Equatable, Sendable {
    /// The highest `to` of the gaps on each marked topic.
    private var marked: [String: UInt64] = [:]

    public init() {}

    /// The marked topics.
    public var topics: Set<String> { Set(marked.keys) }

    public mutating func noteGap(topic: String, to: UInt64, reason: GapReason) {
        guard reason.mayHaveMissedUpdates else { return }
        marked[topic] = max(marked[topic] ?? 0, to)
    }

    /// A full snapshot of `topic` numbered `seq` has been applied.
    public mutating func noteSnapshot(topic: String, seq: UInt64?) {
        guard let seq, let to = marked[topic], seq > to else { return }
        marked.removeValue(forKey: topic)
    }

    public mutating func reset() { marked = [:] }
}
