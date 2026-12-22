#if !os(tvOS)
// NostromoKit — DiagSender.swift
//
// The scheduler that decides when a performance snapshot goes to the paired Mac. Pure: time comes from an
// injected `DiagClock`, the snapshot from an injected closure, the wire from an injected `send`. It sends
// nothing unless sharing is on, the primary announced `client_diagnostics_v1`, the app is connected and the
// app is in the foreground. Periodic: every 5 minutes. Manual: `sendNow()`, at most once per 20 s so the
// button never meets the daemon's own rate limit. The status is the daemon's `client_diagnostics_result`
// for the matching `seq` only; never "Delivered" without one.

import Foundation

public final class DiagSender {
    public static let periodicIntervalMs: UInt64 = 300_000
    public static let manualThrottleMs: UInt64 = 20_000
    public static let rateLimitedBackoffMs: UInt64 = 60_000
    public static let answerTimeoutMs: UInt64 = 10_000

    public struct LastOutcome: Equatable {
        public let seq: UInt32
        public let outcome: DiagReportOutcome
        public let atMs: UInt64
    }

    /// What the Settings line says.
    public enum Status: Equatable {
        /// Nothing sent yet (or nothing worth saying).
        case idle
        /// Sent less than 10 s ago, no answer yet.
        case sending
        /// Sent, and no answer within 10 s.
        case sentNoAnswerYet
        /// The daemon stored the last report (at this monotonic time).
        case delivered(atMs: UInt64)
        /// The daemon said `rate_limited`; the next periodic send waits.
        case busy
        /// The daemon refused the last report for another reason.
        case rejected(DiagReportOutcome)
    }

    public var shareEnabled = false
    public var featurePresent = false
    public var connected = false
    public var foreground = false

    public private(set) var lastOutcome: LastOutcome?

    private let clock: DiagClock
    private let snapshot: (DiagReason) -> ClientDiagSnapshot
    private let send: (ClientDiagnosticsReport) -> Bool
    private var nextSeq: UInt32 = 1
    private var pending: (seq: UInt32, atMs: UInt64)?
    private var lastSendMs: UInt64?
    private var eligibleSinceMs: UInt64?
    private var notBeforeMs: UInt64 = 0

    public init(clock: DiagClock,
                snapshot: @escaping (DiagReason) -> ClientDiagSnapshot,
                send: @escaping (ClientDiagnosticsReport) -> Bool) {
        self.clock = clock
        self.snapshot = snapshot
        self.send = send
    }

    /// Call about once a second. Sends a periodic report when due; returns whether it did.
    @discardableResult
    public func tick() -> Bool {
        let now = clock.nowMs
        guard canSend(foregroundNeeded: true) else {
            eligibleSinceMs = nil
            return false
        }
        if eligibleSinceMs == nil { eligibleSinceMs = now }
        let baseline = lastSendMs ?? eligibleSinceMs ?? now
        guard now >= baseline + Self.periodicIntervalMs, now >= notBeforeMs else { return false }
        return transmit(.periodic, now: now)
    }

    /// "Send snapshot now": a manual report, at most once per 20 s. Returns whether one went.
    @discardableResult
    public func sendNow() -> Bool {
        let now = clock.nowMs
        guard canSend(foregroundNeeded: false) else { return false }
        if let last = lastSendMs, now < last + Self.manualThrottleMs { return false }
        return transmit(.manual, now: now)
    }

    /// The daemon's answer. Ignored unless `seq` is the report still waiting for one.
    public func handleResult(seq: UInt32, outcome: DiagReportOutcome) {
        guard let pending, pending.seq == seq else { return }
        let now = clock.nowMs
        self.pending = nil
        lastOutcome = LastOutcome(seq: seq, outcome: outcome, atMs: now)
        if outcome == .rateLimited { notBeforeMs = now + Self.rateLimitedBackoffMs }
    }

    public var status: Status {
        if let pending {
            return clock.nowMs >= pending.atMs + Self.answerTimeoutMs ? .sentNoAnswerYet : .sending
        }
        guard let last = lastOutcome else { return .idle }
        switch last.outcome {
        case .stored: return .delivered(atMs: last.atMs)
        case .rateLimited: return .busy
        default: return .rejected(last.outcome)
        }
    }

    // MARK: - Private

    private func canSend(foregroundNeeded: Bool) -> Bool {
        shareEnabled && featurePresent && connected && (foreground || !foregroundNeeded)
    }

    private func transmit(_ reason: DiagReason, now: UInt64) -> Bool {
        let seq = nextSeq
        nextSeq &+= 1
        guard send(ClientDiagnosticsReport(seq: seq, snapshot: snapshot(reason))) else { return false }
        lastSendMs = now
        pending = (seq, now)
        return true
    }
}
#endif
