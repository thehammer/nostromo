// Nostromo iOS — TranscriptBlocks.swift
//
// How one turn renders, shared by the primary's TranscriptView and the read-only HostedChatView.
// `expandableTools` (a host name) is set only by the hosted chat: tool calls and results then render
// as one expandable row per call. When nil, rendering is exactly the primary's.

import SwiftUI
import NostromoKit

// MARK: - TurnCard

struct TurnCard: View {
    let turn:      DaemonTurn
    let canAnswer: Bool
    let onAnswer:  (String) -> Void
    /// The host name when this is the read-only hosted chat; nil for the primary's transcript.
    var expandableTools: String? = nil
    /// Hosted chat only: where each question stands and what a choice does (Act tier). Nil elsewhere.
    var hostedQuestions: HostedQuestionContext? = nil
    /// Hosted chat only: this device's own name, so a message from another device says so.
    var ownDeviceName: String? = nil

    /// Which tool rows are expanded (view-local, default collapsed; keyed by `tool_use_id`).
    @State private var expanded: Set<String> = []

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            // A message the CLI injected (a peer's, a skill, context) is not the
            // user's: a muted, labelled marker row, never a user bubble. The
            // daemon's stand-in `userInput` for it is not drawn.
            if let injected = WakeMarkerText.injectedTurnMarker(for: turn.origin) {
                InjectedMarkerRow(marker: injected)
            } else if turn.userParts.count >= 2 {
                // Several messages the daemon merged into one turn: one bubble each, in the
                // order typed, then a muted caption.
                VStack(alignment: .trailing, spacing: 6) {
                    ForEach(Array(turn.userParts.enumerated()), id: \.offset) { _, part in
                        HStack {
                            Spacer()
                            Text(part)
                                .padding(.horizontal, 12)
                                .padding(.vertical, 8)
                                .background(Color.accentColor.opacity(0.15))
                                .clipShape(RoundedRectangle(cornerRadius: 12))
                        }
                    }
                    Text("sent together")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                    if let other = sentFromName {
                        Text("from \(other)").font(.caption2).foregroundStyle(.secondary)
                    }
                }
                .accessibilityElement(children: .contain)
                .accessibilityLabel("Sent together, \(turn.userParts.count) messages")
            } else if !turn.userInput.isEmpty {
                // User message
                VStack(alignment: .trailing, spacing: 2) {
                    HStack {
                        Spacer()
                        Text(turn.userInput)
                            .padding(.horizontal, 12)
                            .padding(.vertical, 8)
                            .background(Color.accentColor.opacity(0.15))
                            .clipShape(RoundedRectangle(cornerRadius: 12))
                    }
                    if let other = sentFromName {
                        Text("from \(other)").font(.caption2).foregroundStyle(.secondary)
                    }
                }
            }

            // Assistant blocks
            if let host = expandableTools {
                hostedBlocks(host: host)
            } else {
                ForEach(Array(turn.blocks.enumerated()), id: \.offset) { _, block in
                    BlockView(block: block, canAnswer: canAnswer, onAnswer: onAnswer)
                }
            }
        }
    }

    /// The name of the device this turn's message was sent from, said neutrally: the host names a
    /// device by name only (no id), so another device with the same name cannot be told from this
    /// one and is never presented as the operator's own. Nil for a message typed on the host and
    /// outside the hosted chat.
    private var sentFromName: String? {
        guard ownDeviceName != nil else { return nil }
        return turn.sentFrom?.deviceName
    }

    /// Tool calls and their results fold into one row per call; everything else renders as usual.
    @ViewBuilder
    private func hostedBlocks(host: String) -> some View {
        let rows = HostedChatToolRow.rows(in: turn, host: host)
        let items = hostedItems()
        ForEach(items, id: \.offset) { item in
            switch item.kind {
            case .tool(let callIndex):
                if rows.indices.contains(callIndex) {
                    HostedToolRow(row: rows[callIndex], host: host, turnIsRunning: !turn.isComplete, isExpanded: expandedBinding(item.key))
                }
            case .other(let block):
                BlockView(block: block, canAnswer: canAnswer, onAnswer: onAnswer,
                          hostedQuestions: hostedQuestions, turnId: turn.id, blockIndex: item.offset,
                          ownDeviceName: ownDeviceName)
            }
        }
    }

    private struct HostedItem {
        enum Kind { case tool(callIndex: Int), other(DaemonTurnBlock) }
        let offset: Int
        let key: String
        let kind: Kind
    }

    private func hostedItems() -> [HostedItem] {
        var items: [HostedItem] = []
        var calls = 0
        for (offset, block) in turn.blocks.enumerated() {
            switch block {
            case .toolCall(_, _, _, let meta):
                items.append(HostedItem(offset: offset, key: meta.toolUseId ?? "call-\(calls)", kind: .tool(callIndex: calls)))
                calls += 1
            case .toolResult:
                break
            default:
                items.append(HostedItem(offset: offset, key: "", kind: .other(block)))
            }
        }
        return items
    }

    private func expandedBinding(_ key: String) -> Binding<Bool> {
        Binding(
            get: { expanded.contains(key) },
            set: { if $0 { expanded.insert(key) } else { expanded.remove(key) } }
        )
    }
}

// MARK: - HostedToolRow

/// One tool call in the read-only hosted chat: a collapsed summary line that expands to the call's
/// redacted input and output (already capped by the Mac).
struct HostedToolRow: View {
    let row: HostedChatToolRow
    let host: String
    /// The turn is still running; a call in a finished (interrupted or cached) turn never spins.
    let turnIsRunning: Bool
    @Binding var isExpanded: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Button { isExpanded.toggle() } label: {
                HStack(spacing: 6) {
                    Image(systemName: "wrench").imageScale(.small)
                    Text(row.collapsedLine)
                        .font(.caption)
                        .lineLimit(1)
                    if row.isRunning && turnIsRunning {
                        ProgressView().controlSize(.mini)
                    }
                    Spacer(minLength: 0)
                    Text(isExpanded ? HostedChatCopy.showLess : HostedChatCopy.showMore)
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityLabel(row.collapsedLine)
            .accessibilityHint(isExpanded ? HostedChatCopy.showLess : HostedChatCopy.showMore)

            if isExpanded {
                codeBlock(row.inputText)
                if !row.outputText.isEmpty {
                    codeBlock(row.outputText, isError: row.isError)
                }
                if row.outputTruncated {
                    Text(HostedChatCopy.fullOutputOnHost(host))
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 5)
        .background(Color.secondary.opacity(0.1))
        .clipShape(RoundedRectangle(cornerRadius: 8))
    }

    private func codeBlock(_ text: String, isError: Bool = false) -> some View {
        ScrollView(.horizontal) {
            Text(text)
                .font(.system(.caption, design: .monospaced))
                .foregroundStyle(isError ? Color.red : Color.primary)
                .textSelection(.enabled)
                .fixedSize(horizontal: true, vertical: true)
        }
    }
}

// MARK: - InjectedMarkerRow

/// A peer message, loaded skill or injected context: left-aligned (the user's
/// bubbles are right-aligned), muted, no bubble, with a leading glyph (in the
/// kit's line) and a "Peer" / "Skill" / "Injected" label the sender cannot set.
struct InjectedMarkerRow: View {
    let marker: WakeMarkerText.InjectedTurnMarker

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 6) {
            Text(marker.label.uppercased())
                .font(.caption2.weight(.semibold))
                .foregroundStyle(.secondary)
            Text(marker.content.line)
                .font(.caption)
                .foregroundStyle(.secondary)
                .lineLimit(2)
            Spacer(minLength: 0)
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(marker.content.accessibilityLabel)
    }
}

// MARK: - BlockView

struct BlockView: View {
    let block:     DaemonTurnBlock
    let canAnswer: Bool
    let onAnswer:  (String) -> Void
    /// Hosted chat only: a question renders as a `HostedQuestionCard` keyed by `turnId`/`blockIndex`.
    var hostedQuestions: HostedQuestionContext? = nil
    var turnId: String = ""
    var blockIndex: Int = 0
    var ownDeviceName: String? = nil

    var body: some View {
        switch block {
        case .text(let s, _):
            Text(s)
                .font(.body)
                .fixedSize(horizontal: false, vertical: true)
                .textSelection(.enabled)

        case .toolCall(let toolName, let inputSummary, _, _):
            HStack(spacing: 6) {
                Image(systemName: "wrench")
                    .imageScale(.small)
                Text("\(toolName) — \(inputSummary)")
                    .font(.caption)
                    .lineLimit(1)
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 5)
            .background(Color.secondary.opacity(0.1))
            .clipShape(RoundedRectangle(cornerRadius: 8))

        case .toolResult(_, let isError, _):
            HStack(spacing: 6) {
                Image(systemName: isError ? "xmark.circle.fill" : "checkmark.circle.fill")
                    .imageScale(.small)
                    .foregroundStyle(isError ? Color.red : Color.green)
                Text(isError ? "Error" : "Result")
                    .font(.caption)
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 5)
            .background(Color.secondary.opacity(0.1))
            .clipShape(RoundedRectangle(cornerRadius: 8))

        case .resultSummary(let durationMs, _, let isError, let interrupted):
            HStack(spacing: 6) {
                Image(systemName: interrupted ? "stop.circle" : (isError ? "xmark.circle" : "checkmark.circle"))
                    .imageScale(.small)
                    .foregroundStyle(interrupted ? Color.secondary : (isError ? Color.red : Color.green))
                Text(interrupted ? "Interrupted" : (isError ? "Failed" : "Done in \(durationMs / 1000)s"))
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

        case .errorMessage(let msg):
            Label(msg, systemImage: "exclamationmark.triangle.fill")
                .font(.caption)
                .foregroundStyle(.red)
                .lineLimit(2)

        case .askQuestion(let question, let header, let options, let multiSelect, let toolUseId):
            if let hosted = hostedQuestions {
                HostedQuestionCard(
                    question: question, header: header, options: options, multiSelect: multiSelect,
                    key: QuestionKey(toolUseId: toolUseId, turnId: turnId, blockIndex: blockIndex),
                    context: hosted, device: ownDeviceName ?? "device")
            } else {
                AskQuestionPrompt(
                    question: question,
                    header:   header,
                    options:  options,
                    onAnswer: onAnswer,
                    canAnswer: canAnswer
                )
            }

        case .note(_, let text, _):
            // iOS does not subscribe to the model topic yet (M7), so a note never
            // arrives; the case keeps the switch exhaustive and degrades to a quiet line.
            Text(text)
                .font(.caption)
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, alignment: .center)
        }
    }
}
