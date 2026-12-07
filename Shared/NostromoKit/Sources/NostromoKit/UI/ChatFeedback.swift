// NostromoKit — ChatFeedback.swift
//
// Which haptic, if any, a change in the operator's OWN actions earns: a message the host accepted
// (success), one that was not sent, a Stop that failed, an answer that failed (error). The snapshot
// holds only ids and states of what this phone sent. It has no field for turns, stalls, cards,
// questions or approval progress, so something arriving can never buzz.

import Foundation

public enum ChatFeedback {

    public enum Event: Equatable {
        case success
        case error
    }

    public struct Snapshot: Equatable {
        private let messages: [String: SendState]
        private let stop: ControlProgress?
        private let answers: [QuestionKey: ControlProgress]

        public init(messages: [OutgoingMessage], stop: ControlProgress?, answers: [QuestionKey: ControlProgress]) {
            self.messages = Dictionary(messages.map { ($0.id, $0.state) }, uniquingKeysWith: { _, last in last })
            self.stop = stop
            self.answers = answers
        }

        fileprivate func accepted(_ id: String) -> Bool {
            switch messages[id] {
            case .queued?, .delivered?: return true
            default: return false
            }
        }

        fileprivate func refused(_ id: String) -> Bool {
            if case .notSent? = messages[id] { return true }
            return false
        }

        fileprivate var messageIDs: [String] { Array(messages.keys) }

        fileprivate var stopFailed: String? {
            guard let stop, case .failed = stop.state else { return nil }
            return stop.actionId
        }

        fileprivate var failedAnswers: Set<String> {
            Set(answers.values.compactMap { progress in
                if case .failed = progress.state { return progress.actionId }
                return nil
            })
        }
    }

    /// The haptic for `old` -> `new`; `.error` wins over `.success`. Anything already in its state in
    /// `old` earns nothing, so a re-render never repeats one.
    public static func event(from old: Snapshot, to new: Snapshot) -> Event? {
        let ids = new.messageIDs
        let refused = ids.contains { new.refused($0) && !old.refused($0) }
        let stopFailed = new.stopFailed.map { $0 != old.stopFailed } ?? false
        let answerFailed = !new.failedAnswers.subtracting(old.failedAnswers).isEmpty
        if refused || stopFailed || answerFailed { return .error }
        // `.queued` then `.delivered` is one success: only the first acceptance counts.
        if ids.contains(where: { new.accepted($0) && !old.accepted($0) }) { return .success }
        return nil
    }
}
