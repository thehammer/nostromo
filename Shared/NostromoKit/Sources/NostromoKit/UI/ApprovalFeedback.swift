// NostromoKit — ApprovalFeedback.swift
//
// The haptics of the approval card, kept apart from `ChatFeedback` (which has no field for cards, so
// something arriving can never buzz there). Three things earn one:
//   * an answerable card BECOMES the current one while the app is active (a light tick, once per
//     card id: a re-render, reconnect or re-attach of a card already seen is silent);
//   * this phone's own answer, accepted by the host: Allow is success, Deny a light confirmation;
//   * this phone's own answer refused, answered elsewhere, expired or not sent: error.
// Nothing else does: the one-second read, scrolling, Face ID, a card withdrawn unanswered.
//
// The snapshot holds card ids, the app's activity and the phase of this phone's own answers. It has
// no text, tool name, target or host name.

import Foundation

public enum ApprovalFeedback {

    public enum Event: Equatable {
        /// A card became the current one: a light, neutral tick.
        case arrival
        /// This phone's Allow was accepted.
        case allowed
        /// This phone's Deny was accepted.
        case denied
        /// This phone's answer was refused, lost or not sent.
        case refused
    }

    public struct Snapshot: Equatable {
        fileprivate enum Phase: Equatable {
            case inFlight
            case allowed
            case denied
            case refused
        }

        private let currentCardId: String?
        private let seenCardIds: Set<String>
        private let appActive: Bool
        private let phases: [String: Phase]

        /// `seenCardIds`: the cards this view has already had as current (the view adds a card once it
        /// has been current), so a card that comes back is not new.
        public init(currentCardId: String?, seenCardIds: Set<String>, appActive: Bool,
                    answers: [String: ApprovalChoiceState]) {
            self.currentCardId = currentCardId
            self.seenCardIds = seenCardIds
            self.appActive = appActive
            self.phases = answers.compactMapValues { state in
                switch state {
                case .authenticating, .sent: return .inFlight
                case .answered(let choice):  return choice == .allowOnce ? .allowed : .denied
                case .answeredElsewhere, .refused, .expired, .notSent: return .refused
                }
            }
        }

        fileprivate var arrived: String? {
            guard appActive, let currentCardId, !seenCardIds.contains(currentCardId) else { return nil }
            return currentCardId
        }

        fileprivate var isActive: Bool { appActive }
        fileprivate var current: String? { currentCardId }
        fileprivate func phase(_ id: String) -> Phase? { phases[id] }
        fileprivate var answerIds: [String] { Array(phases.keys) }
    }

    /// The haptic for `old` -> `new`. Error wins over success, success over a deny confirmation, and
    /// that over the arrival tick. A state already held in `old` earns nothing.
    public static func event(from old: Snapshot, to new: Snapshot) -> Event? {
        // Only an answer this phone had in flight is its own outcome to feel.
        func cameFromInFlight(_ phase: Snapshot.Phase) -> Bool {
            new.answerIds.contains { new.phase($0) == phase && old.phase($0) == .inFlight }
        }
        if cameFromInFlight(.refused) { return .refused }
        if cameFromInFlight(.allowed) { return .allowed }
        if cameFromInFlight(.denied) { return .denied }
        // A card that has just become current, with the app active before and after (coming back from
        // the background is not an arrival: nothing is queued for later).
        if old.isActive, let id = new.arrived, id != old.current { return .arrival }
        return nil
    }
}
