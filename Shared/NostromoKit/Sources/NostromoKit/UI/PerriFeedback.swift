// NostromoKit — PerriFeedback.swift
//
// The haptics of the Perri tab's cards, kept apart from `ChatFeedback` and `ApprovalFeedback`.
//
// The review card: two things earn one, both the outcome of this phone's own tap on Start review:
//   * the Mac started a run (or said one was running): success;
//   * the start was refused, not sent or not answered: error.
// Nothing else does: a review someone else started, its progress, a re-render, a reconnect, a cancelled
// Face ID, or an answer that arrives after "no answer" was already felt.
//
// The decisions (`DecisionMemory`): one this phone could post, the first time it is seen while the app is in
// use; and the outcome of this phone's own answer (posted, left, or not done), once. A re-offer, a replay, a
// reconnect, a cancelled Face ID, another device's answer and an auto post are silent.
//
// Auto mode (`AutoMemory`): the outcome of this phone's own tap, and a Mac whose auto mode stopped by itself while
// the app is in use, once per stop. What it posts, a replay, a reconnect and a cancelled Face ID are silent.
//
// None holds a text: the ids of decisions and of this phone's taps, and a host's name as a key.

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

    // MARK: - Decisions

    public enum DecisionEvent: Equatable {
        /// A decision this phone can post an answer to has arrived.
        case decisionReady
        /// This phone's own answer was posted.
        case posted
        /// This phone left it for the Mac.
        case left
        /// This phone's own answer was refused, not sent, beaten by another, or not posted.
        case notDone
    }

    /// What was already felt, fed every host's decisions each time they or this phone's answers change.
    public struct DecisionMemory {
        /// The decisions already announced, by host. A host not in it was never looked at.
        private var seen: [String: Set<String>] = [:]
        /// This phone's taps that have no outcome yet, and those whose outcome was felt.
        private var pending: Set<String> = []
        private var settled: Set<String> = []

        public init() {}

        /// The haptic for `cards`, all of `host`'s decisions as they are now. The first call for a host is its
        /// baseline: what is there already is not news.
        public mutating func event(host: String, cards: [PerriDecisionCardModel], appActive: Bool) -> DecisionEvent? {
            var events: [DecisionEvent] = []
            for card in cards {
                if let outcome = outcome(of: card) { events.append(outcome) }
            }
            if let known = seen[host] {
                let new = Set(cards.filter { $0.canPostHere && !known.contains($0.card.id) }.map(\.card.id))
                seen[host] = known.union(new)
                if appActive, !new.isEmpty { events.append(.decisionReady) }
            } else {
                seen[host] = Set(cards.map(\.card.id))
            }
            return [.notDone, .posted, .left, .decisionReady].first(where: events.contains)
        }

        /// The outcome of this phone's answer on `card`, the first time it is known.
        private mutating func outcome(of card: PerriDecisionCardModel) -> DecisionEvent? {
            guard let attempt = card.input.attempt, !settled.contains(attempt.id) else { return nil }
            guard let outcome = Self.outcome(attempt, card.card) else {
                pending.insert(attempt.id)
                return nil
            }
            settled.insert(attempt.id)
            return pending.remove(attempt.id) == nil ? nil : outcome
        }

        /// nil while it has none.
        private static func outcome(_ attempt: PerriAnswerAttempt, _ card: PerriDeviceDecisionCard) -> DecisionEvent? {
            switch attempt.phase {
            case .authenticating, .sending:               return nil
            case .refused, .expired, .answeredElsewhere:  return .notDone
            case .accepted:                               break
            }
            if attempt.answer == .leave { return .left }
            // Offered again: the answer it accepted was not posted.
            if card.nonce != attempt.nonce { return .notDone }
            switch card.state {
            case .posted:             return .posted
            case .notPosted, .stale:  return .notDone
            default:                  return nil
            }
        }
    }

    // MARK: - Auto mode

    public enum AutoEvent: Equatable {
        /// This phone turned it on, or kept it on.
        case turnedOn
        /// This phone turned it off.
        case turnedOff
        /// This phone's own turn on was refused or not sent.
        case notTurnedOn
        /// A Mac's auto mode turned itself off, or lapsed.
        case stopped
    }

    /// What was already felt. Fed each card as it comes, and this phone's tap on that Mac as it changes.
    public struct AutoMemory {
        /// Whether each Mac was on by its last card since the link came up. One not in it was never heard from.
        private var wasOn: [String: Bool] = [:]
        /// The stops already seen, felt or not.
        private var stops: Set<String> = []
        /// This phone's taps that have no outcome yet.
        private var pending: Set<String> = []

        public init() {}

        /// The link came up again: what each Mac says first is a replay, not news.
        public mutating func linkRestarted() { wasOn = [:] }

        /// `card` is one that just came, nil when only `attempt` changed.
        public mutating func event(host: String, card: PerriDeviceAutoCard?, attempt: PerriAutoAttempt?,
                                   appActive: Bool) -> AutoEvent? {
            let stopped = card.map { noteStop(host: host, card: $0) } ?? false
            if let outcome = outcome(of: attempt) { return outcome }
            return stopped && appActive ? .stopped : nil
        }

        /// Whether `card` says it stopped by itself, for the first time and after being on.
        private mutating func noteStop(host: String, card: PerriDeviceAutoCard) -> Bool {
            let before = wasOn[host]
            wasOn[host] = card.isOn
            guard card.state == .tripped || card.state == .lapsed else { return false }
            let isNew = stops.insert("\(host)|\(card.endedMin ?? 0)").inserted
            return isNew && before == true
        }

        private mutating func outcome(of attempt: PerriAutoAttempt?) -> AutoEvent? {
            guard let attempt else { return nil }
            switch attempt.phase {
            case .authenticating, .sending:
                pending.insert(attempt.id)
                return nil
            case .accepted:
                guard pending.remove(attempt.id) != nil else { return nil }
                return attempt.kind == .turnOff ? .turnedOff : .turnedOn
            case .refused, .expired, .noAnswer:
                guard pending.remove(attempt.id) != nil, attempt.kind != .turnOff else { return nil }
                return .notTurnedOn
            }
        }
    }
}
