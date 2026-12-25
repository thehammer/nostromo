// Nostromo iOS — TranscriptBlocks.swift
//
// How one turn renders, shared by the paired machine's TranscriptView and the read-only HostedChatView.
// Both pass `expandableTools` (a host name) and `hostedItems` (from `HostedChatLayout`): tool calls render
// as one row per call, replies as markdown. The hosted chat never passes `readsSafe`, so it keeps true:
// always copyable, always expandable. TranscriptView passes it from `PairedMachineReads`: replies cannot
// be selected and tool rows do not expand while the paired machine's reads are not safe (decision 24).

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
    /// Hosted chat only: what the turn draws, from `HostedChatLayout` (the fold: a subagent's blocks
    /// are one row under their Agent call). Nothing of the turn is drawn without it.
    var hostedItems: [HostedChatLayout.Item] = []
    /// The reader may copy replies and expand tool and subagent rows. True everywhere but the paired
    /// machine's conversation while its reads are not safe (`PairedMachineReads`).
    var readsSafe: Bool = true
    /// Hosted chat only: the Focus reading of `hostedItems` (the Mac's Focus rule, from the Kit). Nil
    /// draws every item as today (All activity).
    var readingRows: [ChatReading.Row]? = nil
    /// Hosted chat only: this turn's place in a run of Mother notices (`NoticeRuns`). The last turn of a
    /// run draws the one card for all of it; a plain turn draws its own card.
    var noticeRole: NoticeRuns.Role = .plain

    /// Which tool rows are expanded (view-local, default collapsed; keyed by `tool_use_id`).
    @State private var expanded: Set<String> = []
    /// The operator's explicit open/close of a fold in Focus (view-local; keyed by fold key). A fold
    /// without a choice starts as the Kit says.
    @State private var foldChoices: [String: Bool] = [:]

    var body: some View {
        let _ = DiagProbe.render(.turnCard)
        VStack(alignment: .leading, spacing: 8) {
            // A turn the daemon says the user did not type (a Mother or PR notice, a subscription, a
            // skill, a summary, other injected context, another session's message, a background-task
            // wake, terminal output or a follow notice) is a muted, labelled marker row, never a user
            // bubble. The rule keys on the daemon's origin only (`TurnUserSlot`); a message sent from a
            // device is always a message.
            switch TurnUserSlot.of(turn) {
            case .marker(let marker, let leftover):
                if let card = WakeMarkerText.motherCard(for: turn, role: noticeRole) {
                    MotherEventCard(card: card, selectable: readsSafe, isExpanded: expandedBinding("marker"))
                } else {
                    InjectedMarkerRow(marker: marker, isExpanded: expandedBinding("marker"))
                }
                if let leftover {
                    // Text the agent received that the marker does not explain: shown, never hidden.
                    HStack {
                        Spacer()
                        Text(verbatim: leftover)
                            .padding(.horizontal, 12)
                            .padding(.vertical, 8)
                            .background(Color.accentColor.opacity(0.15))
                            .clipShape(RoundedRectangle(cornerRadius: 12))
                    }
                }
            case .message:
                if turn.userParts.count >= 2 {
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
                        if turn.imageCount > 0 { PictureChip(count: turn.imageCount) }
                        Text("sent together")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                        if let other = sentFromName {
                            Text("from \(other)").font(.caption2).foregroundStyle(.secondary)
                        }
                    }
                    .accessibilityElement(children: .contain)
                    .accessibilityLabel("Sent together, \(turn.userParts.count) messages")
                } else if !turn.userInput.isEmpty || turn.imageCount > 0 {
                    // User message
                    VStack(alignment: .trailing, spacing: 2) {
                        // A message that is only pictures has no bubble, only the chip.
                        if !(turn.userInput == ActCopy.imageOnlyText && turn.imageCount > 0) && !turn.userInput.isEmpty {
                            HStack {
                                Spacer()
                                Text(turn.userInput)
                                    .padding(.horizontal, 12)
                                    .padding(.vertical, 8)
                                    .background(Color.accentColor.opacity(0.15))
                                    .clipShape(RoundedRectangle(cornerRadius: 12))
                            }
                        }
                        if turn.imageCount > 0 { PictureChip(count: turn.imageCount) }
                        if let other = sentFromName {
                            Text("from \(other)").font(.caption2).foregroundStyle(.secondary)
                        }
                    }
                }
            }

            // Assistant blocks
            if let host = expandableTools {
                if let rows = readingRows {
                    readingBlocks(host: host, rows: rows)
                } else {
                    hostedBlocks(host: host)
                }
            } else {
                ForEach(Array(turn.blocks.enumerated()), id: \.offset) { _, block in
                    BlockView(block: block, canAnswer: canAnswer, onAnswer: onAnswer, selectable: readsSafe)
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

    /// What `HostedChatLayout` made of the turn: one row per tool call, one collapsed row per subagent,
    /// everything else as usual.
    @ViewBuilder
    private func hostedBlocks(host: String, only shown: [String]? = nil) -> some View {
        let shownIds = shown.map(Set.init)
        ForEach(hostedItems.filter { shownIds?.contains($0.id) ?? true }, id: \.id) { item in
            switch item {
            case .tool(let key, let row):
                HostedToolRow(row: row, host: host, turnIsRunning: !turn.isComplete, isExpanded: expandedBinding(key),
                              expandable: readsSafe)
            case .agent(let agent):
                HostedSubagentRowView(agent: agent, isExpanded: expandedBinding("agent:" + agent.key),
                                      expandable: readsSafe)
            case .block(let index, let block):
                // A reply that did not change is not drawn again when the turn grows (`BlockView.==`).
                BlockView(block: block, canAnswer: canAnswer, onAnswer: onAnswer,
                          hostedQuestions: hostedQuestions, turnId: turn.id, blockIndex: index,
                          ownDeviceName: ownDeviceName, richReply: true, selectable: readsSafe)
                    .equatable()
            }
        }
    }

    /// Focus: the turn's rows, each either items drawn as themselves or a fold (activity, or a tool
    /// group) that starts as the Kit says and opens to the items it holds.
    @ViewBuilder
    private func readingBlocks(host: String, rows: [ChatReading.Row]) -> some View {
        ForEach(rows) { row in
            switch row.kind {
            case .items(let ids):
                hostedBlocks(host: host, only: ids)
            case .fold(let fold):
                HostedFoldRow(fold: fold, isExpanded: foldBinding(fold))
                if foldChoices[fold.key] ?? fold.startsOpen {
                    hostedBlocks(host: host, only: fold.memberIds).padding(.leading, 12)
                }
            }
        }
    }

    private func foldBinding(_ fold: ChatReading.Fold) -> Binding<Bool> {
        Binding(
            get: { foldChoices[fold.key] ?? fold.startsOpen },
            set: { foldChoices[fold.key] = $0 }
        )
    }

    private func expandedBinding(_ key: String) -> Binding<Bool> {
        Binding(
            get: { expanded.contains(key) },
            set: { if $0 { expanded.insert(key) } else { expanded.remove(key) } }
        )
    }
}

// MARK: - HostedFoldRow

/// One Focus fold: the Kit's summary of the activity (or tool group) behind it, with a spinner while
/// it is live and a tap to open or close. Inert apart from that one button.
struct HostedFoldRow: View {
    let fold: ChatReading.Fold
    @Binding var isExpanded: Bool
    @Environment(\.dynamicTypeSize) private var dynamicTypeSize

    var body: some View {
        Button { isExpanded.toggle() } label: {
            HStack(spacing: 6) {
                Image(systemName: fold.source == .activity ? "list.bullet.indent" : "wrench").imageScale(.small)
                Text(verbatim: fold.title)
                    .font(.caption)
                    .lineLimit(dynamicTypeSize.isAccessibilitySize ? nil : 2)
                if fold.isLive {
                    ProgressView().controlSize(.mini)
                }
                Spacer(minLength: 0)
                Text(verbatim: isExpanded ? HostedChatCopy.showLess : HostedChatCopy.showMore)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }
            .frame(minHeight: 44)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(fold.accessibilityLabel)
        .accessibilityHint(isExpanded ? HostedChatCopy.showLess : HostedChatCopy.showMore)
        .padding(.horizontal, 10)
        .padding(.vertical, 5)
        .background(Color.secondary.opacity(0.1))
        .clipShape(RoundedRectangle(cornerRadius: 8))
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
    /// False while the paired machine's reads are not safe: only the collapsed line is drawn.
    var expandable: Bool = true

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if expandable {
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
            } else {
                HStack(spacing: 6) {
                    Image(systemName: "wrench").imageScale(.small)
                    Text(row.collapsedLine)
                        .font(.caption)
                        .lineLimit(1)
                    if row.isRunning && turnIsRunning {
                        ProgressView().controlSize(.mini)
                    }
                    Spacer(minLength: 0)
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

// MARK: - HostedSubagentRowView

/// A subagent as one collapsed row: its name, its live state, and (expanded) what it did. Its text
/// is shown here, in the group, never as the main agent's reply.
struct HostedSubagentRowView: View {
    let agent: HostedSubagentRow
    @Binding var isExpanded: Bool
    /// False while the paired machine's reads are not safe: a title and a state, no steps and no text.
    var expandable: Bool = true

    var body: some View {
        if expandable { expandableBody } else { plainBody }
    }

    private var plainBody: some View {
        HStack(spacing: 6) {
            Image(systemName: "person.2").imageScale(.small)
            VStack(alignment: .leading, spacing: 1) {
                Text(agent.plainTitle).font(.caption).lineLimit(1)
                Text(agent.stateWord).font(.caption2).foregroundStyle(.secondary).lineLimit(1)
            }
            if agent.state == .running || agent.state == .runningInBackground {
                ProgressView().controlSize(.mini)
            }
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 5)
        .background(Color.secondary.opacity(0.1))
        .clipShape(RoundedRectangle(cornerRadius: 8))
        .accessibilityElement(children: .combine)
    }

    private var expandableBody: some View {
        VStack(alignment: .leading, spacing: 6) {
            Button { isExpanded.toggle() } label: {
                HStack(spacing: 6) {
                    Image(systemName: "person.2").imageScale(.small)
                    VStack(alignment: .leading, spacing: 1) {
                        Text(agent.title).font(.caption).lineLimit(1)
                        Text(agent.stateLine).font(.caption2).foregroundStyle(.secondary).lineLimit(1)
                    }
                    if agent.state == .running || agent.state == .runningInBackground {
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
            .accessibilityLabel("\(agent.title), \(agent.stateLine)")
            .accessibilityHint(isExpanded ? HostedChatCopy.showLess : HostedChatCopy.showMore)

            if isExpanded {
                ForEach(Array(agent.entries.enumerated()), id: \.offset) { _, entry in
                    switch entry {
                    case .text(let text):
                        Text(text).font(.caption).foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                    case .tool(let row):
                        Text(row.collapsedLine).font(.caption2).lineLimit(1)
                    }
                }
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 5)
        .background(Color.secondary.opacity(0.1))
        .clipShape(RoundedRectangle(cornerRadius: 8))
    }
}

// MARK: - MotherEventCard

/// A Mother job notice, drawn as an event card (never a user bubble): an icon and tint from the job's
/// state, the one-line headline the Kit built (title, state, cost, PR), "N updates" when it stands for a
/// run, and a tap to open the detail lines and the text the agent received. Every string is drawn
/// literally; the raw text is selectable only when `selectable` (`readsSafe`). The only tap target is the header.
struct MotherEventCard: View {
    let card: MotherNoticeCard
    /// The raw text may be selected (the reader's reads are safe).
    let selectable: Bool
    @Binding var isExpanded: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Button { isExpanded.toggle() } label: { header }
                .buttonStyle(.plain)
                .accessibilityElement(children: .ignore)
                .accessibilityLabel(card.accessibilityLabel)
                .accessibilityHint(isExpanded ? HostedChatCopy.showLess : HostedChatCopy.showMore)
            if isExpanded {
                ForEach(Array(card.detailLines.enumerated()), id: \.offset) { _, line in
                    Text(verbatim: line)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
                rawText
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 8)
        .background(tint.opacity(0.10))
        .clipShape(RoundedRectangle(cornerRadius: 10))
    }

    private var header: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Image(systemName: symbol)
                .foregroundStyle(tint)
            VStack(alignment: .leading, spacing: 2) {
                Text(verbatim: "MOTHER")
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(.secondary)
                Text(verbatim: card.headline)
                    .font(.subheadline)
                    .lineLimit(2)
                if card.updateCount > 1 {
                    Text(verbatim: "\(card.updateCount) updates")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
            }
            Spacer(minLength: 0)
            Text(verbatim: isExpanded ? HostedChatCopy.showLess : HostedChatCopy.showMore)
                .font(.caption2)
                .foregroundStyle(.secondary)
        }
        .contentShape(Rectangle())
    }

    @ViewBuilder private var rawText: some View {
        if selectable {
            Text(verbatim: card.rawText)
                .font(.caption2.monospaced())
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
                .textSelection(.enabled)
        } else {
            Text(verbatim: card.rawText)
                .font(.caption2.monospaced())
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private var symbol: String {
        switch card.style {
        case .succeeded: return "checkmark.circle.fill"
        case .failed:    return "xmark.octagon.fill"
        case .attention: return "exclamationmark.bubble.fill"
        case .running:   return "arrow.triangle.2.circlepath"
        case .cancelled: return "slash.circle"
        case .neutral:   return "bell.fill"
        }
    }

    private var tint: Color {
        switch card.style {
        case .succeeded: return .green
        case .failed:    return .red
        case .attention: return .orange
        case .running:   return .blue
        case .cancelled: return .gray
        case .neutral:   return .secondary
        }
    }
}

// MARK: - InjectedMarkerRow

/// A turn the daemon says the user did not type (a Mother or PR notice, a subscription, a skill, a peer
/// message, a background-task wake, terminal output, other injected context): left-aligned (the user's
/// bubbles are right-aligned), muted, no bubble, with a leading glyph (in the kit's line) and a label
/// ("Mother", "Peer", "Skill", ...) the sender cannot set. When the marker has detail lines, a tap shows
/// them. Every string is drawn literally: no markdown, no link, nothing tappable but the expand toggle.
struct InjectedMarkerRow: View {
    let marker: WakeMarkerText.InjectedTurnMarker
    @Binding var isExpanded: Bool

    var body: some View {
        if marker.isExpandable {
            Button { isExpanded.toggle() } label: { content }
                .buttonStyle(.plain)
                .accessibilityElement(children: .ignore)
                .accessibilityLabel(marker.content.accessibilityLabel)
                .accessibilityHint(isExpanded ? HostedChatCopy.showLess : HostedChatCopy.showMore)
        } else {
            content
                .accessibilityElement(children: .ignore)
                .accessibilityLabel(marker.content.accessibilityLabel)
        }
    }

    private var content: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Text(verbatim: marker.label.uppercased())
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(.secondary)
                Text(verbatim: marker.content.line)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .lineLimit(2)
                Spacer(minLength: 0)
                if marker.isExpandable {
                    Text(verbatim: isExpanded ? HostedChatCopy.showLess : HostedChatCopy.showMore)
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
            }
            if marker.isExpandable && isExpanded {
                ForEach(Array(marker.content.tooltipLines.enumerated()), id: \.offset) { _, line in
                    Text(verbatim: line)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
        }
        .contentShape(Rectangle())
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
    /// Hosted chat only: an assistant reply is drawn as markdown. Everywhere else it stays literal.
    var richReply: Bool = false
    /// A reply may be selected and copied.
    var selectable: Bool = true

    var body: some View {
        switch block {
        case .text(let s, _):
            if richReply {
                ReplyMarkdownView(text: s, selectable: selectable)
                    .equatable()
            } else if selectable {
                Text(s)
                    .font(.body)
                    .fixedSize(horizontal: false, vertical: true)
                    .textSelection(.enabled)
            } else {
                Text(s)
                    .font(.body)
                    .fixedSize(horizontal: false, vertical: true)
            }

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

/// Equatable so a streaming turn redraws only its new block: a reply is drawn from its text and
/// `selectable` (and the markdown switch, which each call site passes as a constant, so it never differs
/// between two draws of one row). Every other kind of block compares unequal and is drawn as before (a
/// question card reads the question context, which `==` does not see).
extension BlockView: Equatable {
    static func == (lhs: BlockView, rhs: BlockView) -> Bool {
        guard case .text(let left, _) = lhs.block, case .text(let right, _) = rhs.block else { return false }
        return left == right && lhs.selectable == rhs.selectable
    }
}

/// "1 picture" under a message that came with pictures. Only the count: the bytes never come back.
private struct PictureChip: View {
    let count: Int

    var body: some View {
        Label(PictureCountText.text(count), systemImage: "photo")
            .font(.caption)
            .foregroundStyle(.secondary)
    }
}
