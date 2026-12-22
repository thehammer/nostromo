// NostromoKit — HostedTurnQuestions.swift
//
// The question state one turn of the hosted chat draws: only that turn's questions, as plain values. A
// turn's row compares this with `==`, so a question changing in one turn redraws that turn alone, and a
// turn with no question is not redrawn when the chat's gates (may answer, Face ID up) change. Pure.

import Foundation

public struct HostedTurnQuestions: Equatable {
    /// Where each of the turn's questions stands.
    public let states: [QuestionKey: QuestionState]
    /// Where this device's answer to each of the turn's questions stands.
    public let progress: [QuestionKey: ControlProgress]
    /// The turn's questions whose answer is unlocking, signing or waiting for its result.
    public let inFlight: Set<QuestionKey>
    /// This device may answer (false for a turn with no question: no card reads it).
    public let canAnswer: Bool
    /// The Face ID prompt is up (false for a turn with no question: no card reads it).
    public let unlocking: Bool

    /// `keys`: the turn's questions (`HostedChatLayout.Turn.questionKeys`). The other arguments are the
    /// whole chat's; only the entries for `keys` are kept, and `inFlight` is asked for those keys only.
    public init(keys: [QuestionKey], states: [QuestionKey: QuestionState],
                progress: [QuestionKey: ControlProgress], canAnswer: Bool, unlocking: Bool,
                inFlight: (QuestionKey) -> Bool) {
        var ownStates: [QuestionKey: QuestionState] = [:]
        var ownProgress: [QuestionKey: ControlProgress] = [:]
        var ownInFlight: Set<QuestionKey> = []
        for key in keys {
            if let state = states[key] { ownStates[key] = state }
            if let step = progress[key] { ownProgress[key] = step }
            if inFlight(key) { ownInFlight.insert(key) }
        }
        self.states = ownStates
        self.progress = ownProgress
        self.inFlight = ownInFlight
        self.canAnswer = keys.isEmpty ? false : canAnswer
        self.unlocking = keys.isEmpty ? false : unlocking
    }
}

extension HostedChatLayout.Turn {
    /// The key of each question card the turn draws, in order: one per `askQuestion` block item, keyed
    /// by the block's place in the daemon turn (the same key the card itself uses).
    public var questionKeys: [QuestionKey] {
        items.compactMap { item in
            guard case .block(let index, .askQuestion(_, _, _, _, let toolUseId)) = item else { return nil }
            return QuestionKey(toolUseId: toolUseId, turnId: turn.id, blockIndex: index)
        }
    }
}
