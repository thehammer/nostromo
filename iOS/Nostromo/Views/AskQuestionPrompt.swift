// Nostromo iOS — AskQuestionPrompt.swift
//
// SwiftUI view for an askQuestion block. Renders option buttons that send
// the selection back via session_send (same mechanism as a regular user
// message). First tap disables all buttons and fires onAnswer.
//
// Reply format mirrors macOS ReplView.swift:1370-1375:
//   - question empty  → option.label
//   - question present → "<label>\n\n(This answers your question: "<q>" — please proceed.)"

import SwiftUI
import NostromoKit

struct AskQuestionPrompt: View {
    let question:  String
    let header:    String
    let options:   [DaemonAskOption]
    let onAnswer:  (String) -> Void
    /// False where the device may not answer: the options are shown as text, with no button.
    var canAnswer: Bool = true

    @State private var answered = false

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if !header.isEmpty {
                Text(header)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            if !question.isEmpty {
                Text(question)
                    .font(.subheadline)
            }

            if canAnswer {
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(options, id: \.label) { option in
                        Button {
                            guard !answered else { return }
                            answered = true
                            let reply: String
                            if question.isEmpty {
                                reply = option.label
                            } else {
                                reply = "\(option.label)\n\n(This answers your question: \"\(question)\" — please proceed.)"
                            }
                            onAnswer(reply)
                        } label: {
                            VStack(alignment: .leading, spacing: 2) {
                                Text(option.label)
                                    .font(.subheadline)
                                    .fontWeight(.medium)
                                if !option.description.isEmpty {
                                    Text(option.description)
                                        .font(.caption)
                                        .foregroundStyle(.secondary)
                                }
                            }
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(.horizontal, 12)
                            .padding(.vertical, 8)
                            .background(Color.accentColor.opacity(answered ? 0.05 : 0.12))
                            .clipShape(RoundedRectangle(cornerRadius: 10))
                        }
                        .disabled(answered)
                    }
                }
            } else {
                // No device that may not answer gets a button: the options are text.
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(options, id: \.label) { option in
                        VStack(alignment: .leading, spacing: 2) {
                            Text(option.label)
                                .font(.subheadline)
                                .fontWeight(.medium)
                            if !option.description.isEmpty {
                                Text(option.description)
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.horizontal, 12)
                        .padding(.vertical, 8)
                        .background(Color.accentColor.opacity(0.05))
                        .clipShape(RoundedRectangle(cornerRadius: 10))
                    }
                }
            }

            if !canAnswer {
                Text(ReasonPhrases.answerOn(host: nil))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
        }
        .padding(.vertical, 4)
    }
}

// MARK: - Hosted question card (Act tier)

/// What the hosted chat hands a question card: where each question stands, whether this device may
/// answer, and what to do when it chooses. The card calls `answer` and nothing else.
struct HostedQuestionContext {
    let host: String
    let states: [QuestionKey: QuestionState]
    let progress: [QuestionKey: ControlProgress]
    /// An Act device on an accepted, open focus: the choices may be tapped.
    let canAnswer: Bool
    /// Whether an answer to this question is unlocking, signing or waiting (`HostedChatActions.answerInFlight`).
    let inFlight: (QuestionKey) -> Bool
    /// The Face ID prompt is up: no choice may be tapped meanwhile.
    let unlocking: Bool
    let answer: (QuestionKey, QuestionOption) -> Void
}

/// An `askQuestion` block in the hosted chat: its choices, the recommended one marked, tappable
/// only while it is open and answerable by this device.
struct HostedQuestionCard: View {
    let question: String
    let header: String
    let options: [DaemonAskOption]
    let multiSelect: Bool
    let key: QuestionKey
    let context: HostedQuestionContext
    let device: String

    var body: some View {
        let display = HostedQuestionDisplay.resolve(
            state: context.states[key], progress: context.progress[key], canAnswer: context.canAnswer,
            multiSelect: multiSelect, host: context.host, device: device, inFlight: context.inFlight(key))
        VStack(alignment: .leading, spacing: 8) {
            if !header.isEmpty {
                Text(header).font(.caption).foregroundStyle(.secondary)
            }
            if !question.isEmpty {
                Text(question).font(.subheadline)
            }
            VStack(alignment: .leading, spacing: 6) {
                ForEach(Array(options.enumerated()), id: \.offset) { index, option in
                    Button {
                        context.answer(key, QuestionOption(index: index, label: option.label))
                    } label: {
                        optionLabel(option)
                    }
                    .buttonStyle(.plain)
                    .disabled(!HostedQuestionDisplay.tappable(display, unlocking: context.unlocking))
                }
            }
            if let caption = caption(display) {
                Text(caption)
                    .font(.caption)
                    .foregroundStyle(isFailure(display) ? Color.red : Color.secondary)
            }
        }
        .padding(.vertical, 4)
    }

    private func optionLabel(_ option: DaemonAskOption) -> some View {
        let recommended = HostedQuestionDisplay.isRecommended(option)
        return VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 6) {
                Text(option.label).font(.subheadline).fontWeight(.medium)
                if recommended { Image(systemName: "star.fill").imageScale(.small).foregroundStyle(.yellow) }
            }
            if !option.description.isEmpty {
                Text(option.description).font(.caption).foregroundStyle(.secondary)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(Color.accentColor.opacity(recommended ? 0.2 : 0.1))
        .clipShape(RoundedRectangle(cornerRadius: 10))
    }

    private func caption(_ display: HostedQuestionDisplay) -> String? {
        switch display {
        case .answered(let text), .answerOnHost(let text), .failed(let text): return text
        case .sending: return ActCopy.sending
        case .interactive, .closed: return nil
        }
    }

    private func isFailure(_ display: HostedQuestionDisplay) -> Bool {
        if case .failed = display { return true }
        return false
    }
}

// Probe for the bundle and archive gates. Never merged.
