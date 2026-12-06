// Nostromo iOS — ApprovalCardView.swift
//
// A waiting tool-permission prompt of a focus on a personal Mac, as the phone may answer it: the
// exact text in full (never truncated, hidden characters drawn as the Mac card's tokens), the full
// working directory, the agent's own claim, the time left, and two buttons: Allow once and Deny.
// Nothing else: no "this session", "always allow", note, stop or batch answer exists on a device.
//
// What the buttons do is decided in NostromoKit (`ApprovalCardControls`, `ApprovalCardModel`,
// `ReadToEndGate`); this view draws it. Allow stays off until the whole text has been on screen:
// the end sentinel below the last line, seen inside the text's scroll view, or VoiceOver focus on the
// last line. When the end cannot be observed (no geometry event within a second) Allow becomes
// "Review to allow" and opens a full-screen paged reader whose last page enables it.

import SwiftUI
import NostromoKit

struct ApprovalCardView: View {
    let model: ApprovalCardModel
    @ObservedObject var actions: HostedChatActions

    @State private var readGate = ReadToEndGate()
    @State private var viewportHeight: CGFloat = 0
    @State private var sentinelMinY: CGFloat = .infinity
    @State private var showsReader = false
    /// Bumped once a second after the card appears so the read mode is re-evaluated.
    @State private var tick = 0
    @AccessibilityFocusState private var focusedLine: Int?

    private static let space = "approvalText"

    init(model: ApprovalCardModel, actions: HostedChatActions) {
        self.model = model
        self.actions = actions
        // Known before the first layout, so the first geometry event is never for an unknown card.
        var gate = ReadToEndGate()
        gate.cardAppeared(digest: model.localDigest, at: .now)
        _readGate = State(initialValue: gate)
    }

    var body: some View {
        TimelineView(.periodic(from: .now, by: 1)) { _ in
            content(nowMs: actions.primaryNowMs)
        }
        .task(id: model.localDigest) {
            readGate.cardAppeared(digest: model.localDigest, at: .now)
            try? await Task.sleep(for: ReadToEndGate.fallbackAfter + .milliseconds(50))
            tick += 1
        }
        .fullScreenCover(isPresented: $showsReader) {
            ApprovalReaderView(model: model, onLastPage: { readGate.lastPageShown(digest: model.localDigest) })
        }
    }

    private func content(nowMs: UInt64) -> some View {
        let state = actions.approvalProgress[model.card.cardId]
        let mode = model.readMode(gate: readGate, at: .now)
        let controls = ApprovalCardControls(model: model, readGate: readGate, state: state, mode: mode, nowMs: nowMs)
        _ = tick
        return VStack(alignment: .leading, spacing: 10) {
            Text(model.header)
                .font(.headline)
            if let cwd = model.workingDirectory {
                Text(cwd)
                    .font(.system(.caption, design: .monospaced))
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if model.card.textOmitted {
                Text(ActCopy.textNotSent)
                    .font(.subheadline)
            } else {
                textBox
            }
            ForEach(Array(model.extraLines.enumerated()), id: \.offset) { _, line in
                Text(line)
                    .font(.system(.caption, design: .monospaced))
            }
            ForEach(Array(model.previewLines.enumerated()), id: \.offset) { _, line in
                Text(line.text)
                    .font(.caption)
                    .foregroundStyle(line.hasWarning ? Color.orange : Color.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if let claim = model.agentClaim {
                Text(claim)
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Text(model.timeLeft(atMs: nowMs))
                .font(.caption)
                .foregroundStyle(.secondary)
            if let why = model.denyOnlyText {
                Text(why)
                    .font(.subheadline)
                    .fixedSize(horizontal: false, vertical: true)
            } else if !controls.allowEnabled, !controls.allowOpensReader {
                Text(ActCopy.readToAllow)
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            if let status = actions.approvalStatusText(cardId: model.card.cardId, denyOnly: model.card.denyOnly) {
                Text(status)
                    .font(.subheadline.weight(.semibold))
                    .fixedSize(horizontal: false, vertical: true)
            }
            buttons(controls)
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.secondary.opacity(0.1))
        .clipShape(RoundedRectangle(cornerRadius: 10))
    }

    // MARK: Text

    /// The whole text in a vertical scroll view, with a zero-height sentinel after the last line.
    private var textBox: some View {
        ScrollView(.vertical) {
            VStack(alignment: .leading, spacing: 2) {
                ForEach(Array(model.lines.enumerated()), id: \.offset) { index, line in
                    Text(Self.attributed(line))
                        .font(.system(.footnote, design: .monospaced))
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .fixedSize(horizontal: false, vertical: true)
                        .accessibilityLabel(line.spokenText)
                        .accessibilityFocused($focusedLine, equals: index)
                }
                Color.clear
                    .frame(height: 0)
                    .onGeometryChange(for: CGFloat.self) { $0.frame(in: .named(Self.space)).minY } action: { minY in
                        sentinelMinY = minY
                        endMoved()
                    }
            }
            .padding(8)
        }
        .coordinateSpace(name: Self.space)
        .frame(maxHeight: 260)
        .fixedSize(horizontal: false, vertical: true)
        .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { height in
            viewportHeight = height
            endMoved()
        }
        .background(Color(.secondarySystemBackground))
        .clipShape(RoundedRectangle(cornerRadius: 8))
        .onChange(of: focusedLine) { _, line in
            if line == model.lines.count - 1 { readGate.endBecameVisible(digest: model.localDigest) }
        }
    }

    /// A geometry event arrived: the end can be observed. When the sentinel is inside the visible
    /// bounds the end has been on screen. (A text that fits is read as soon as it is laid out.)
    private func endMoved() {
        readGate.geometryReported(digest: model.localDigest)
        if viewportHeight > 0, sentinelMinY <= viewportHeight + 1 {
            readGate.endBecameVisible(digest: model.localDigest)
        }
    }

    private static func attributed(_ line: ApprovalRenderLine) -> AttributedString {
        var out = AttributedString()
        for run in line.runs {
            var piece = AttributedString(run.text)
            switch run.kind {
            case .invisible:
                piece.foregroundColor = .white
                piece.backgroundColor = .orange
            case .nonAscii:
                piece.foregroundColor = .blue
            case .separator:
                piece.foregroundColor = .secondary
            case .plain:
                break
            }
            out += piece
        }
        return out
    }

    // MARK: Buttons

    private func buttons(_ controls: ApprovalCardControls) -> some View {
        HStack(spacing: 12) {
            Button(ActCopy.denyAnswer, role: .destructive) {
                actions.answerApproval(card: model, answer: .deny)
            }
            .buttonStyle(.bordered)
            .disabled(!controls.denyEnabled)
            if controls.showsAllow {
                Button(controls.allowTitle) {
                    if controls.allowOpensReader {
                        showsReader = true
                    } else {
                        actions.answerApproval(card: model, answer: .allowOnce)
                    }
                }
                .buttonStyle(.borderedProminent)
                .disabled(!controls.allowEnabled)
            }
        }
    }
}
