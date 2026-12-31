// NostromoKit — MissedUpdatesAutoRefresh.swift
//
// When a list marked by a `gap` is refreshed without a tap. `DaemonStore` runs the timers and says
// what time it is; this only keeps the rule.

import Foundation

/// idle -> pending (a mark) -> in flight (the subscription was started over) -> idle (every covered
/// mark cleared, or the time to clear them ran out). At most one refresh per `minimumInterval`.
public struct MissedUpdatesAutoRefresh: Equatable, Sendable {
    /// From the mark to the refresh: a snapshot may clear it first.
    public static let delay: TimeInterval = 2
    /// How soon a refresh that had to wait (a sheet, a signature, no link) is looked at again.
    public static let heldRetry: TimeInterval = 1
    /// How long a refresh has to clear the marks before they are shown.
    public static let settleWindow: TimeInterval = 10
    public static let minimumInterval: TimeInterval = 60

    public enum Phase: Equatable, Sendable { case idle, pending, inFlight }

    public private(set) var phase: Phase = .idle
    /// The marked topics the pending or in-flight refresh answers for: no notice is shown for them.
    public private(set) var covered: Set<String> = []
    private var lastRefresh: Date?

    public init() {}

    /// `topic` was marked; `marked` is every marked topic. A mark made while a refresh is in flight,
    /// or too soon after one, is not covered. True when a refresh has just become pending.
    public mutating func noteMark(_ topic: String, marked: Set<String>, startsRefresh: Bool, at now: Date) -> Bool {
        switch phase {
        case .pending:
            covered.insert(topic)
        case .inFlight:
            covered.remove(topic)
        case .idle:
            let isTooSoon = lastRefresh.map { now.timeIntervalSince($0) < Self.minimumInterval } ?? false
            guard startsRefresh, !isTooSoon else { return false }
            phase = .pending
            covered = marked
            return true
        }
        return false
    }

    /// The marks are now `marked`. True when that left a pending or in-flight refresh nothing to do.
    public mutating func keepOnly(_ marked: Set<String>) -> Bool {
        guard phase != .idle else { return false }
        covered.formIntersection(marked)
        guard covered.isEmpty else { return false }
        finish()
        return true
    }

    /// The pending refresh is being made now.
    public mutating func begin(at now: Date) {
        phase = .inFlight
        lastRefresh = now
    }

    /// Nothing is pending or in flight any more. The minimum interval still counts.
    public mutating func finish() {
        phase = .idle
        covered = []
    }
}
