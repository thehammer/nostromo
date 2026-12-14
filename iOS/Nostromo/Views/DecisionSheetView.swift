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
            if let model = store.decisionCardModel(ref: ref, confirming: confirming,
                                                   legacyAnswers: legacyAnswer != nil) {
                card(model)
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
            }
            .padding()
            .frame(maxWidth: 560, alignment: .leading)
            .frame(maxWidth: .infinity)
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
        .disabled(!model.isAnswerable)
    }

    private func dismissRow(_ model: DecisionCardModel) -> some View {
        Button("Dismiss", role: .cancel) { confirming = .dismiss }
            .frame(maxWidth: .infinity)
            .disabled(!model.isAnswerable)
    }

    /// The tap to confirm: only while the card is still answerable (it may have ended since the tap).
    private func confirmingSelection(_ model: DecisionCardModel) -> DecisionSelection? {
        if case .confirming(let selection) = model.state { return selection }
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
            }
        }
        .padding(12)
        .background(Color.secondary.opacity(0.12))
        .clipShape(RoundedRectangle(cornerRadius: 10))
    }

    @ViewBuilder
    private func footer(_ model: DecisionCardModel) -> some View {
        if let status = model.statusLine {
            Text(status)
                .font(.subheadline)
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
            guard let choice = model.card.choices.first(where: { $0.id == id }) else { return }
            actions.answer(card: model, choice: choice)
        case .dismiss:
            actions.dismiss(card: model)
        }
    }
}
