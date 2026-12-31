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
    /// The topics some list shows the notice for.
    public static var listTopics: Set<String> { motherTopics.union(perriTopics) }

    /// Is the notice due for a list that follows `topics`, given the store's `missed` set?
    public static func isDue(for topics: Set<String>, missed: Set<String>) -> Bool {
        !topics.isDisjoint(with: missed)
    }
}

/// Which topics may have missed updates, and when a full snapshot makes the mark moot. Pure.
///
/// A `gap` says frames up to `to` were not delivered. A topic whose frame replaces its list whole
/// (`mother_jobs`, `perri_state`) is current again once such a frame numbered above `to` has been applied,
/// or once any such frame of a LATER connection has, so the mark clears without a Refresh. On the same
/// connection a frame with no number, an older one, or one of another type or host proves nothing.
///
/// A resume the daemon cannot cover is sent the snapshot first, with no number, and the
/// `replay_window_exceeded` gap after it: that snapshot is current, so the gap marks nothing.
/// A daemon restart never marks: the snapshots that came with it replaced the lists.
public struct MissedUpdatesMarks: Equatable, Sendable {
    private struct Mark: Equatable {
        /// The highest `to` of the gaps on the topic.
        var to: UInt64
        /// A connection has been made since the last of them.
        var isFromEarlierConnection = false
    }

    private var marked: [String: Mark] = [:]
    /// The topics whose full snapshot has been applied on this connection.
    private var snapshotted: Set<String> = []

    public init() {}

    /// The marked topics.
    public var topics: Set<String> { Set(marked.keys) }

    /// A new connection was made (its `Welcome` arrived).
    public mutating func noteConnection() {
        snapshotted = []
        for topic in marked.keys { marked[topic]?.isFromEarlierConnection = true }
    }

    /// Whether the gap left `topic` marked as missing updates it did not already have.
    @discardableResult
    public mutating func noteGap(topic: String, to: UInt64, reason: GapReason) -> Bool {
        guard reason.mayHaveMissedUpdates else { return false }
        if reason == .replayWindowExceeded, snapshotted.contains(topic) {
            marked.removeValue(forKey: topic)
            return false
        }
        marked[topic] = Mark(to: max(marked[topic]?.to ?? 0, to))
        return true
    }

    /// A full snapshot of `topic` numbered `seq` has been applied.
    public mutating func noteSnapshot(topic: String, seq: UInt64?) {
        snapshotted.insert(topic)
        guard let mark = marked[topic] else { return }
        if mark.isFromEarlierConnection || seq.map({ $0 > mark.to }) == true {
            marked.removeValue(forKey: topic)
        }
    }

    public mutating func clear(_ topics: Set<String>) {
        for topic in topics { marked.removeValue(forKey: topic) }
    }

    public mutating func reset() { marked = [:] }
}
