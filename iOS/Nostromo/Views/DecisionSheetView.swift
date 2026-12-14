// Nostromo iOS — DecisionSheetView.swift
//
// The decision card: one `nostromo.ask_decision` request, answered from this phone or iPad. It shows who
// is asking and where, the whole prompt and detail, every choice with its detail and the time left.
// Tapping a choice (or Dismiss) puts the exact label and host in a confirm line; Send runs Face ID and
// sends the answer signed by this device. Cancelling Face ID sends nothing and the card stays as it was.
// A card this device may not answer is read-only: "Answer it on <host>" and one line saying why.
//
// Everything the card decides comes from `DecisionCardModel` (Kit); this view draws it. It holds no
// answered or resolved state of its own: where an answer stands is `DecisionActions.progress`, and how
// the host said the decision ended is `DaemonStore.decisionEndings`. The one thing it keeps is the tap
// that is waiting for its confirmation. The same layout serves iPhone and iPad (it scrolls and is
// width-limited), with no device-specific branch.
//
// Nothing can be tapped until the card has been on screen for a moment (`ReadToEndGate`, keyed on the card's
// digest, so a changed decision starts again) and, for a long text, until its end has been on screen too: the
// approval card's rule, so a card that pops up on its own cannot be answered by two quick taps.
//
// Presented from exactly one place, `NostromoApp.swift`'s `ContentView`, above the root TabView, so it is
// never inside a lazy container and never recycled across requests. Closing the sheet sends nothing.

import SwiftUI
import NostromoKit

struct DecisionSheetView: View {
    let ref: DecisionRef
    /// Over the legacy transport the answer is unsigned and goes through this (the app's one
    /// `answerDecision` site); nil on the WebSocket transport, whose answers are signed.
    let legacyAnswer: ((DecisionSelection) -> Void)?
    let onClose: () -> Void

    @EnvironmentObject private var store: DaemonStore
    @ObservedObject private var actions: DecisionActions
    /// The tap waiting for Send or Cancel.
    @State private var confirming: DecisionSelection?
    /// How long this card has been shown and whether its end has been seen.
    @State private var gate = ReadToEndGate()
    @State private var boxFrame: CGRect = .zero
    @State private var markerFrame: CGRect = .zero
    @Environment(\.scenePhase) private var scenePhase

    init(ref: DecisionRef, actions: DecisionActions, legacyAnswer: ((DecisionSelection) -> Void)? = nil,
         onClose: @escaping () -> Void) {
        self.ref = ref
        self.actions = actions
        self.legacyAnswer = legacyAnswer
        self.onClose = onClose
    }

    var body: some View {
        // The time left follows the primary's clock: redrawn every second.
        TimelineView(.periodic(from: .now, by: 1)) { _ in
            if let drawn = store.decisionCardModel(ref: ref, confirming: confirming,
                                                   legacyAnswers: legacyAnswer != nil) {
                card(drawn.gated(drawn.isGateOpen(in: gate, at: .now)))
            } else {
                gone
            }
        }
        .presentationDetents([.medium, .large])
    }

    // MARK: - The card

    private func card(_ model: DecisionCardModel) -> some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                header(model)

                VStack(alignment: .leading, spacing: 6) {
                    Text(model.prompt)
                        .font(.headline)
                    if let detail = model.detail {
                        Text(detail)
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                    }
                }

                VStack(spacing: 10) {
                    ForEach(model.choices) { choice in
                        choiceRow(choice, model: model)
                    }
                }

                if model.readOnlyReason == nil, !model.isResolved {
                    dismissRow(model)
                }
                if let selection = confirmingSelection(model), let line = model.confirmLine(for: selection) {
                    confirmBox(line, selection: selection, model: model)
                }
                footer(model)
                // The end of the text, for the gate.
                Color.clear
                    .frame(height: 0)
                    .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { frame in
                        markerFrame = frame
                        endMoved(model)
                    }
            }
            .padding()
            .frame(maxWidth: 560, alignment: .leading)
            .frame(maxWidth: .infinity)
        }
        .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { frame in
            boxFrame = frame
            endMoved(model)
        }
        .onAppear { gate.cardAppeared(digest: model.localDigest, at: .now) }
        .onChange(of: model.localDigest) { _, digest in gate.cardAppeared(digest: digest, at: .now) }
        .onChange(of: scenePhase) { _, phase in
            if phase == .active { endMoved(model) } else { gate.visibilityInterrupted(at: .now) }
        }
        .onDisappear { gate.visibilityInterrupted(at: .now) }
    }

    /// A geometry event arrived: the end can be observed. It counts as seen while its marker is inside the
    /// scroll area; a full second there continuously opens the gate of a long text.
    private func endMoved(_ model: DecisionCardModel) {
        let digest = model.localDigest
        gate.geometryReported(digest: digest)
        if ApprovalEndVisibility.endIsVisible(marker: markerFrame, textBox: boxFrame, visibleArea: boxFrame) {
            gate.endBecameVisible(digest: digest, at: .now)
        } else {
            gate.endLeftScreen(digest: digest, at: .now)
        }
    }

    private func header(_ model: DecisionCardModel) -> some View {
        HStack(alignment: .firstTextBaseline) {
            Text(model.header)
                .font(.caption)
                .foregroundStyle(.secondary)
            Spacer()
            if let left = model.timeLeft {
                Text(left)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .monospacedDigit()
            }
        }
    }

    private func choiceRow(_ choice: DecisionCardModel.DrawnChoice, model: DecisionCardModel) -> some View {
        Button {
            confirming = .choice(choice.id)
        } label: {
            VStack(alignment: .leading, spacing: 2) {
                Text(choice.label)
                    .font(.subheadline)
                    .fontWeight(.medium)
                if let detail = choice.detail {
                    Text(detail)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 12)
            .padding(.vertical, 8)
            .background(Color.accentColor.opacity(confirming == .choice(choice.id) ? 0.28 : 0.12))
            .clipShape(RoundedRectangle(cornerRadius: 10))
        }
        .disabled(!model.canTap)
        .accessibilityAddTraits(confirming == .choice(choice.id) ? .isSelected : [])
    }

    private func dismissRow(_ model: DecisionCardModel) -> some View {
        Button("Dismiss", role: .cancel) { confirming = .dismiss }
            .frame(maxWidth: .infinity)
            .disabled(!model.canTap)
            .accessibilityAddTraits(confirming == .dismiss ? .isSelected : [])
    }

    /// The tap to confirm: only while the card is still answerable (it may have ended, or run out of time,
    /// since the tap).
    private func confirmingSelection(_ model: DecisionCardModel) -> DecisionSelection? {
        if model.isAnswerable, case .confirming(let selection) = model.state { return selection }
        return nil
    }

    private func confirmBox(_ line: String, selection: DecisionSelection, model: DecisionCardModel) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(line)
                .font(.subheadline)
            HStack {
                Button("Cancel", role: .cancel) { confirming = nil }
                Spacer()
                Button("Send") { send(selection, model: model) }
                    .buttonStyle(.borderedProminent)
                    .disabled(!model.canTap)
                    .accessibilityHint("Face ID follows")
            }
        }
        .padding(12)
        .background(Color.secondary.opacity(0.12))
        .clipShape(RoundedRectangle(cornerRadius: 10))
    }

    @ViewBuilder
    private func footer(_ model: DecisionCardModel) -> some View {
        if let status = model.statusLine ?? model.failureLine {
            Text(status)
                .font(.subheadline)
                .foregroundStyle(.secondary)
        }
        if model.isAnswerable, !model.gateOpen {
            Text(model.requiresEndSeen ? ReasonPhrases.decisionReadToEnd : ReasonPhrases.decisionReadFirst)
                .font(.caption)
                .foregroundStyle(.secondary)
        }
        if !model.isResolved, let answerOn = model.answerOnLine {
            VStack(alignment: .leading, spacing: 4) {
                Text(answerOn)
                    .font(.subheadline)
                if let why = model.readOnlyReasonLine {
                    Text(why)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }
        }
        Button(model.isResolved ? "Done" : "Close") { onClose() }
            .frame(maxWidth: .infinity)
    }

    private var gone: some View {
        VStack(spacing: 16) {
            Text(ReasonPhrases.decisionNoLongerWaiting)
                .font(.subheadline)
                .foregroundStyle(.secondary)
            Button("Done") { onClose() }
        }
        .padding()
    }

    // MARK: - Sending

    private func send(_ selection: DecisionSelection, model: DecisionCardModel) {
        confirming = nil
        if let legacyAnswer {
            legacyAnswer(selection)
            return
        }
        switch selection {
        case .choice(let id):
            guard let choice = model.card.choice(withId: id) else { return }
            actions.answer(card: model, choice: choice)
        case .dismiss:
            actions.dismiss(card: model)
        }
    }
}
