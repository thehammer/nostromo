// NostromoKit — SessionAutostartWire.swift
//
// The daemon's `session_autostart_state` frame: how many focus sessions are waiting to start and
// why, and each focus's last start attempt. Local peers only. Every word is a closed enum with an
// `.unknown` case, so a newer daemon's word never costs the frame.

import Foundation

/// Why starts are waiting (`waiting.reason`).
public enum AutostartWaitingReason: String, Equatable, Sendable, CaseIterable {
    case lowMemory = "low_memory"
    case limit
    case staggering
    case notReady = "not_ready"
    case unknown
}

/// What caused the last attempt (`last_trigger`).
public enum AutostartTrigger: String, Equatable, Sendable, CaseIterable {
    case boot, notice, sweep, unknown
}

/// What the last attempt came to (`last_outcome`).
public enum AutostartOutcome: String, Equatable, Sendable, CaseIterable {
    case started
    case alreadyRunning = "already_running"
    case deferredNotReady = "deferred_not_ready"
    case deferredLowMemory = "deferred_low_memory"
    case floor
    case limit
    case crashLoop = "crash_loop"
    case failed
    case notEligible = "not_eligible"
    case optedOut = "opted_out"
    case stoppedByUser = "stopped_by_user"
    case unknown
}

/// Why a focus is held (`held`).
public enum AutostartHold: String, Equatable, Sendable, CaseIterable {
    case crashLoop = "crash_loop"
    case unknown
}

private extension RawRepresentable where RawValue == String {
    /// The case for `word`, or `fallback` for a word this app does not know.
    static func word(_ word: String, fallback: Self) -> Self { Self(rawValue: word) ?? fallback }
}

public struct AutostartWaiting: Equatable, Sendable {
    public let count: Int
    public let reason: AutostartWaitingReason

    public init(count: Int, reason: AutostartWaitingReason) {
        self.count = count
        self.reason = reason
    }
}

public struct AutostartEntry: Equatable, Sendable {
    public let tag: String
    public let eligible: Bool
    public let lastAttemptAt: Date?
    public let lastStartedAt: Date?
    public let lastTrigger: AutostartTrigger?
    public let lastOutcome: AutostartOutcome?
    public let held: AutostartHold?
    public let failures: Int
    public let nextAttemptAfter: Date?
    /// Why this focus is queued and has not started yet. Nil when it is not queued, and from an older
    /// daemon, which only said how many were waiting.
    public let waiting: AutostartWaitingReason?

    public init(tag: String, eligible: Bool, lastAttemptAt: Date? = nil, lastStartedAt: Date? = nil,
                lastTrigger: AutostartTrigger? = nil, lastOutcome: AutostartOutcome? = nil,
                held: AutostartHold? = nil, failures: Int = 0, nextAttemptAfter: Date? = nil,
                waiting: AutostartWaitingReason? = nil) {
        self.tag = tag
        self.eligible = eligible
        self.lastAttemptAt = lastAttemptAt
        self.lastStartedAt = lastStartedAt
        self.lastTrigger = lastTrigger
        self.lastOutcome = lastOutcome
        self.held = held
        self.failures = failures
        self.nextAttemptAfter = nextAttemptAfter
        self.waiting = waiting
    }
}

public struct SessionAutostartState: Equatable, Sendable, Decodable {
    public let max: Int
    public let staggerSecs: Int
    public let waiting: AutostartWaiting?
    public let entries: [AutostartEntry]

    public init(max: Int, staggerSecs: Int, waiting: AutostartWaiting? = nil, entries: [AutostartEntry] = []) {
        self.max = max
        self.staggerSecs = staggerSecs
        self.waiting = waiting
        self.entries = entries
    }

    /// The entry for `tag`, nil when the daemon has none.
    public func entry(tag: String) -> AutostartEntry? { entries.first { $0.tag == tag } }

    enum CodingKeys: String, CodingKey {
        case max, waiting, entries
        case staggerSecs = "stagger_secs"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        max = try c.decode(Int.self, forKey: .max)
        staggerSecs = try c.decode(Int.self, forKey: .staggerSecs)
        waiting = try c.decodeIfPresent(WaitingWire.self, forKey: .waiting)?.value
        entries = try c.decodeIfPresent([EntryWire].self, forKey: .entries)?.map(\.value) ?? []
    }

    private struct WaitingWire: Decodable {
        let count: Int
        let reason: String
        var value: AutostartWaiting {
            AutostartWaiting(count: count, reason: .word(reason, fallback: .unknown))
        }
    }

    private struct EntryWire: Decodable {
        let tag: String
        let eligible: Bool
        let last_attempt_at: String?
        let last_started_at: String?
        let last_trigger: String?
        let last_outcome: String?
        let held: String?
        let failures: Int?
        let next_attempt_after: String?
        let waiting: String?

        var value: AutostartEntry {
            AutostartEntry(
                tag: tag, eligible: eligible,
                lastAttemptAt: last_attempt_at.flatMap(Self.date),
                lastStartedAt: last_started_at.flatMap(Self.date),
                lastTrigger: last_trigger.map { .word($0, fallback: .unknown) },
                lastOutcome: last_outcome.map { .word($0, fallback: .unknown) },
                held: held.map { .word($0, fallback: .unknown) },
                failures: failures ?? 0,
                nextAttemptAfter: next_attempt_after.flatMap(Self.date),
                waiting: waiting.map { .word($0, fallback: .unknown) })
        }

        /// RFC 3339, with or without fractional seconds.
        private static func date(_ text: String) -> Date? {
            let frac = ISO8601DateFormatter()
            frac.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
            let basic = ISO8601DateFormatter()
            basic.formatOptions = [.withInternetDateTime]
            return frac.date(from: text) ?? basic.date(from: text)
        }
    }
}
