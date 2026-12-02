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
    /// False over the WebSocket transport (it sends nothing that changes state): the options are
    /// shown but cannot be tapped.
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
                    .disabled(answered || !canAnswer)
                }
            }

            if !canAnswer {
                Text("Answer it on your Mac")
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
    let answer: (QuestionKey, QuestionOption) -> Void
}

/// What a hosted question card shows (PRD A8, A15).
enum HostedQuestionDisplay: Equatable {
    /// Open and answerable by this device: the choices can be tapped.
    case interactive
    /// An answer of this device is on its way.
    case sending
    /// "Answered on <surface>: <choice>": taps do nothing.
    case answered(String)
    /// "Answer it on <host>": taps do nothing (Watch device, multi-question or multi-select).
    case answerOnHost(String)
    /// This device's answer was refused: the reason; the choices can be tapped again.
    case failed(String)
    /// A held question that ended with no answer: nothing to tap, nothing to say.
    case closed

    static func resolve(state: QuestionState?, progress: ControlProgress?, canAnswer: Bool,
                        multiSelect: Bool, host: String, device: String) -> HostedQuestionDisplay {
        let onHost = HostedChatCopy.answerOnHost(host)
        if multiSelect { return .answerOnHost(onHost) }
        switch state {
        case .answered(let by, let choice)?:
            return .answered(HostedChatCopy.answered(on: by, choice: choice ?? ""))
        case .closed?:
            return .closed
        case .open(answerable: true)?:
            guard canAnswer else { return .answerOnHost(onHost) }
            switch progress?.state {
            case .sending?:
                return .sending
            case .answered(let by, let choice)?, .answeredElsewhere(let by, let choice)?:
                return .answered(HostedChatCopy.answered(on: by, choice: choice ?? ""))
            case .failed(let reason)?:
                return .failed(ActCopy.text(for: reason, host: host, device: device))
            default:
                return .interactive
            }
        case .open(answerable: false)?, .unknown?, nil:
            return .answerOnHost(onHost)
        }
    }

    /// The recommended choice: its label ends "(Recommended)".
    static func isRecommended(_ option: DaemonAskOption) -> Bool {
        option.label.trimmingCharacters(in: .whitespaces).hasSuffix("(Recommended)")
    }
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
            multiSelect: multiSelect, host: context.host, device: device)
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
                    .disabled(!tappable(display))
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

    private func tappable(_ display: HostedQuestionDisplay) -> Bool {
        switch display {
        case .interactive, .failed: return true
        case .sending, .answered, .answerOnHost, .closed: return false
        }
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
