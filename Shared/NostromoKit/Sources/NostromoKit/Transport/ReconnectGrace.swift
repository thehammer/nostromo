// NostromoKit — ReconnectGrace.swift
//
// What a reconnect the app started itself may show. When the app ends a healthy link on purpose
// (back from the background after a while, or a refresh), the attempt that follows is expected to
// work, so a failure of it inside a short window is not yet "cannot reach Nostromo". The rule is
// pure: time is passed in, nothing here sleeps.
//
//   R1  `deliberateDrop(at:)` opens a window of `window` seconds.
//   R2  `attemptFailed(state:at:)`: notPaired and localNetworkDenied are published at once and close
//       the window (PRD-AC22: the only route to "no longer paired" is never delayed); unreachable
//       inside the window stays "connecting"; any other time it is published.
//   R3  `connected()` closes the window.
//   R4  `userRetry(at:)` closes the window: he asked, so he gets the answer.
//   R5  A drop the app did not start never opens a window, so it is classified as before.

import Foundation

public struct ReconnectGrace: Equatable, Sendable {
    /// How long after a deliberate drop an unreachable result is held back.
    public static let window: TimeInterval = 8

    public enum Verdict: Equatable {
        /// Publish this state now.
        case publish(ConnectionState)
        /// Publish `.connecting` and try again.
        case stayConnecting
    }

    private var until: Date?

    public init() {}

    /// Whether a window is open: the link is being remade quietly.
    public var isQuiet: Bool { until != nil }

    /// The app ended the link on purpose at `t`. A second drop restarts the window.
    public mutating func deliberateDrop(at t: Date) {
        until = t.addingTimeInterval(Self.window)
    }

    /// An attempt failed with `state` at `t`: what to publish.
    public mutating func attemptFailed(state: ConnectionState, at t: Date) -> Verdict {
        guard let until, state == .unreachable, t < until else {
            self.until = nil
            return .publish(state)
        }
        return .stayConnecting
    }

    public mutating func connected() {
        until = nil
    }

    public mutating func userRetry(at t: Date) {
        until = nil
    }
}
