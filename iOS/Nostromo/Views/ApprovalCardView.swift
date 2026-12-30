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
//
// "On screen" is the device's screen: the end marker must be inside the card's text box AND the
// visible area of the chat (`approvalVisibleArea`: the chat's own frame, which excludes the header,
// the composer and the keyboard), and must have stayed there for a second (`ReadToEndGate`).
//
// Every piece of request text goes through `ApprovalBidi` (forced left to right) and the card is
// laid out left to right, so Hebrew or Arabic letters cannot reorder what will run.

import SwiftUI
import NostromoKit

/// The visible area of the chat in the window's coordinates, set by the chat screen.
private struct ApprovalVisibleAreaKey: EnvironmentKey {
    static let defaultValue = CGRect.null
}

extension EnvironmentValues {
    var approvalVisibleArea: CGRect {
        get { self[ApprovalVisibleAreaKey.self] }
        set { self[ApprovalVisibleAreaKey.self] = newValue }
    }
}

struct ApprovalCardView: View {
    let model: ApprovalCardModel
    @ObservedObject var actions: HostedChatActions
    /// The stall is no longer waiting: the card only shows what this phone's answer came to.
    let readOnly: Bool
    /// "1 of 3" when more than one prompt is answerable; nil for a single card.
    let position: String?

    @Environment(\.approvalVisibleArea) private var visibleArea
    @Environment(\.scenePhase) private var scenePhase
    @State private var readGate = ReadToEndGate()
    @State private var markerFrame = CGRect.null
    @State private var boxFrame = CGRect.null
    @State private var showsReader = false
    /// Bumped once a second after the card appears so the read mode is re-evaluated.
    @State private var tick = 0
    @AccessibilityFocusState private var focusedLine: Int?

    init(model: ApprovalCardModel, actions: HostedChatActions, readOnly: Bool = false, position: String? = nil) {
        self.model = model
        self.actions = actions
        self.readOnly = readOnly
        self.position = position
        // Known before the first layout, so the first geometry event is never for an unknown card.
        var gate = ReadToEndGate()
        gate.cardAppeared(digest: model.localDigest, at: .now)
        _readGate = State(initialValue: gate)
    }

    var body: some View {
        TimelineView(.periodic(from: .now, by: 0.25)) { _ in
            content(nowMs: actions.primaryNowMs)
        }
        .environment(\.layoutDirection, .leftToRight)
        // The chat hands an empty area while it is hidden or covered: a second not yet up is dropped, and
        // when it comes back the tap guard restarts (a read card stays read).
        .onChange(of: visibleArea) { old, new in
            switch FocusCardArea.transition(from: old, to: new) {
            case .interrupted: readGate.visibilityInterrupted(at: .now)
            case .chatCameBack: readGate.cardReappeared(digest: model.localDigest, at: .now)
            case .none: break
            }
            endMoved()
        }
        // The one-second read does not run in the background: leaving the foreground (or the card's
        // view going away) drops a second that was not up; coming back re-reads where the end is.
        .onChange(of: scenePhase) { _, phase in
            if phase == .active { endMoved() } else { readGate.visibilityInterrupted(at: .now) }
        }
        .onDisappear { readGate.visibilityInterrupted(at: .now) }
        .task(id: model.localDigest) {
            readGate.cardAppeared(digest: model.localDigest, at: .now)
            try? await Task.sleep(for: ReadToEndGate.fallbackAfter + .milliseconds(50))
            tick += 1
        }
        .fullScreenCover(isPresented: $showsReader) {
            ApprovalReaderView(
                model: model,
                onLastPage: { readGate.lastPageShown(digest: model.localDigest, at: .now) },
                onLeftLastPage: { readGate.endLeftScreen(digest: model.localDigest, at: .now) })
        }
    }

    private func content(nowMs: UInt64) -> some View {
        let state = actions.approvalProgress[model.card.cardId]
        let mode = model.readMode(gate: readGate, at: .now)
        let controls = ApprovalCardControls(model: model, readGate: readGate, state: state, mode: mode,
                                            nowMs: nowMs, now: .now, canAnswer: actions.canSend == .ok,
                                            readOnly: readOnly)
        _ = tick
        return VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .firstTextBaseline) {
                Text(model.shownHeader)
                    .font(.headline)
                if let position {
                    Spacer(minLength: 8)
                    Text(ApprovalBidi.forced(position))
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.secondary)
                }
            }
            if let cwd = model.shownWorkingDirectory {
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
            ForEach(Array(model.shownExtraLines.enumerated()), id: \.offset) { _, line in
                Text(line)
                    .font(.system(.caption, design: .monospaced))
            }
            if !model.previewLines.isEmpty {
                Text(model.previewCaption)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }
            ForEach(Array(model.previewLines.enumerated()), id: \.offset) { _, line in
                Text(ApprovalBidi.forced(line.text))
                    .font(.caption)
                    .foregroundStyle(line.hasWarning ? Color.orange : Color.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if let claim = model.shownAgentClaim {
                Text(claim)
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Text(model.timeLeft(atMs: nowMs))
                .font(.caption)
                .foregroundStyle(.secondary)
            if readOnly {
                EmptyView()
            } else if let why = model.denyOnlyText {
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
            if !controls.readOnly { buttons(controls) }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.secondary.opacity(0.1))
        .clipShape(RoundedRectangle(cornerRadius: 10))
    }

    // MARK: Text

    /// The whole text in a vertical scroll view, with a zero-height marker after the last line.
    private var textBox: some View {
        ScrollView(.vertical) {
            VStack(alignment: .leading, spacing: 2) {
                ForEach(Array(model.lines.enumerated()), id: \.offset) { index, line in
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        // The gutter tells a real new line from a wrapped one: only a line has a number.
                        Text(ApprovalCardModel.gutter(for: line))
                            .font(.system(.caption2, design: .monospaced))
                            .foregroundStyle(.secondary)
                            .frame(width: 28, alignment: .trailing)
                            .accessibilityHidden(true)
                        ApprovalRunText.text(ApprovalBidi.forcedRuns(of: line))
                            .font(.system(.footnote, design: .monospaced))
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .fixedSize(horizontal: false, vertical: true)
                            .accessibilityLabel(line.spokenText)
                            .accessibilityFocused($focusedLine, equals: index)
                    }
                }
                Color.clear
                    .frame(height: 0)
                    .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { frame in
                        markerFrame = frame
                        endMoved()
                    }
            }
            .padding(8)
        }
        .frame(maxHeight: 260)
        .fixedSize(horizontal: false, vertical: true)
        .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { frame in
            boxFrame = frame
            endMoved()
        }
        .background(Color(.secondarySystemBackground))
        .clipShape(RoundedRectangle(cornerRadius: 8))
        .onChange(of: focusedLine) { _, line in
            if line == model.lines.count - 1 {
                readGate.endBecameVisible(digest: model.localDigest, at: .now)
            } else if line != nil {
                endMoved()
            }
        }
    }

    /// A geometry event arrived: the end can be observed. It is on screen only when the marker is inside
    /// the text box AND the visible area of the chat; a second there continuously enables Allow.
    private func endMoved() {
        readGate.geometryReported(digest: model.localDigest)
        if ApprovalEndVisibility.endIsVisible(marker: markerFrame, textBox: boxFrame, visibleArea: visibleArea) {
            readGate.endBecameVisible(digest: model.localDigest, at: .now)
        } else {
            readGate.endLeftScreen(digest: model.localDigest, at: .now)
        }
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

/// Runs of a text the operator answers for, with their hidden and non-ASCII characters marked: the approval
/// card's lines and Perri's review.
enum ApprovalRunText {
    static func text(_ runs: [ApprovalRenderRun]) -> Text {
        var out = AttributedString()
        for run in runs {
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
        return Text(out)
    }
}
