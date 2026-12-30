// NostromoKit — PerriFeedback.swift
//
// The haptics of the Perri tab's review card, kept apart from `ChatFeedback` and `ApprovalFeedback`. Two
// things earn one, both the outcome of this phone's own tap on Start review:
//   * the Mac started a run (or said one was running): success;
//   * the start was refused, not sent or not answered: error.
// Nothing else does: a review someone else started, its progress, a re-render, a reconnect, a cancelled
// Face ID, or an answer that arrives after "no answer" was already felt.
//
// The snapshot holds the ids of this phone's taps and their phase. It has no text and no host name.

import Foundation

public enum PerriFeedback {

    public enum Event: Equatable {
        /// This phone's own start was accepted.
        case runStarted
        /// This phone's own start was refused, not sent or not answered.
        case notStarted
    }

    public struct Snapshot: Equatable {
        fileprivate enum Phase: Equatable { case inFlight, started, failed }

        fileprivate let phases: [String: Phase]

        public init(attempts: [PerriStartAttempt]) {
            phases = Dictionary(attempts.map { attempt in
                switch attempt.phase {
                case .authenticating, .sending:       return (attempt.id, .inFlight)
                case .started:                        return (attempt.id, .started)
                case .refused, .notSent, .noAnswer:   return (attempt.id, .failed)
                }
            }, uniquingKeysWith: { _, last in last })
        }
    }

    /// The haptic for `old` -> `new`. Error wins over success.
    public static func event(from old: Snapshot, to new: Snapshot) -> Event? {
        func cameFromInFlight(_ phase: Snapshot.Phase) -> Bool {
            new.phases.contains { $0.value == phase && old.phases[$0.key] == .inFlight }
        }
        if cameFromInFlight(.failed) { return .notStarted }
        if cameFromInFlight(.started) { return .runStarted }
        return nil
    }
}
