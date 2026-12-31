// Nostromo iOS — PerriDecisionCardView.swift
//
// Perri's decisions of one Mac in the Perri tab: what each PR is, what she recommends, and the answers this
// phone may give. Every word and every rule comes from `PerriDecisionCardModel` and `ActCopy` (Kit); these
// views draw them. An answer posts a review to GitHub as the operator, so it leaves from one place, the
// buttons' actions in `PerriDecisionButtons` (`tests/ios_policy`), and `PerriAnswerStore` decides the rest:
// the read-to-end rule, Face ID, the signature and its minute.
//
// Text the Mac sent is drawn as plain text, forced left to right (`ApprovalBidi`).

import SwiftUI
import NostromoKit

extension PerriDecisionCardModel {
    /// What the app calls this decision: ids only.
    var ref: DecisionRef { DecisionRef(host: host, requestId: card.id) }
}

/// The decisions of `host`, one list section each.
struct PerriDecisionSections: View {
    let host: String
    /// Observed here because `DaemonStore` does not republish them.
    @ObservedObject var answers: PerriAnswerStore
    @ObservedObject var act: DeviceActStore
    /// Return on a keyboard gives the recommended answer of this host's first open decision.
    let takesReturn: Bool
    let onRead: (DecisionRef) -> Void

    @EnvironmentObject private var store: DaemonStore
    @EnvironmentObject private var session: AppSession

    var body: some View {
        let cards = store.perriDecisionCards(host: host)
        let first = cards.first { !$0.buttons.isEmpty }?.ref
        let done = cards.filter(\.isDone)
        let isOpen = session.perriDoneOpen.contains(host)
        sections(cards.filter { !$0.isDone }, first: first)
        if !done.isEmpty {
            Section {
                Button {
                    withAnimation { session.perriDoneOpen.formSymmetricDifference([host]) }
                } label: {
                    HStack {
                        Text(verbatim: "Done (\(done.count))").font(.headline)
                        Spacer()
                        Image(systemName: isOpen ? "chevron.down" : "chevron.right")
                            .foregroundStyle(.secondary)
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityValue(isOpen ? "Expanded" : "Collapsed")
            }
            if isOpen { sections(done, first: first) }
        }
    }

    private func sections(_ cards: [PerriDecisionCardModel], first: DecisionRef?) -> some View {
        ForEach(cards, id: \.ref.id) { card in
            Section {
                PerriDecisionCardView(card: card, answers: answers, isDefault: takesReturn && card.ref == first,
                                      onRead: { onRead(card.ref) })
                    .id(card.ref.id)
            }
        }
    }
}

private struct PerriDecisionCardView: View {
    let card: PerriDecisionCardModel
    let answers: PerriAnswerStore
    let isDefault: Bool
    let onRead: () -> Void

    @State private var confirming: PerriAnswerToConfirm?

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            facts
            if let title = card.readReviewTitle {
                Button(action: onRead) { Label(title, systemImage: "text.alignleft") }
                    .buttonStyle(.borderless)
            }
            PerriDecisionStatus(card: card)
            PerriDecisionButtons(card: card, answers: answers, isDefault: isDefault, confirming: $confirming)
        }
        .padding(.vertical, 4)
        .environment(\.layoutDirection, .leftToRight)
    }

    private var facts: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(alignment: .firstTextBaseline) {
                PerriDecisionHeader(card: card)
                if card.showsAutoTag {
                    Spacer(minLength: 8)
                    Text(ActCopy.perriAutoTag)
                        .font(.caption2)
                        .padding(.horizontal, 6)
                        .padding(.vertical, 2)
                        .background(Color.secondary.opacity(0.15))
                        .clipShape(Capsule())
                }
            }
            line(card.detailLine, .secondary)
            ForEach(Array(card.memberLines.enumerated()), id: \.offset) { _, member in
                line(member, .primary)
            }
            recommendation
            if let reasoning = card.reasoningLine { line(reasoning, .primary) }
            if let withheld = card.withheldLine { line(withheld, .secondary) }
            if let discuss = card.discussLine { line(discuss, .primary) }
            if let skipped = card.autoSkipLine { line(skipped, .secondary) }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(spokenFacts)
    }

    private var recommendation: some View {
        let recommends = card.recommendationLine
        return (Text(verbatim: recommends ?? "").bold().foregroundStyle(Color.accentColor)
            + Text(verbatim: (recommends == nil ? "" : " · ") + card.countsLine).foregroundStyle(.secondary))
            .font(.subheadline)
            .fixedSize(horizontal: false, vertical: true)
    }

    private func line(_ text: String, _ color: Color) -> some View {
        Text(verbatim: ApprovalBidi.forced(text))
            .font(.subheadline)
            .foregroundStyle(color)
            .fixedSize(horizontal: false, vertical: true)
    }

    private var spokenFacts: String {
        ([card.headerLead + card.headerRest, card.showsAutoTag ? ActCopy.perriAutoTagSpoken : nil, card.detailLine]
            + card.memberLines
            + [card.recommendationLine, card.countsLine, card.reasoningLine, card.withheldLine, card.discussLine,
               card.autoSkipLine])
            .compactMap { $0 }.joined(separator: ". ")
    }
}

/// `admin-portal #6463 · Fix referral status filter · by dana-k`, the PR in bold.
struct PerriDecisionHeader: View {
    let card: PerriDecisionCardModel

    var body: some View {
        (Text(verbatim: ApprovalBidi.forced(card.headerLead)).bold() + Text(verbatim: ApprovalBidi.forced(card.headerRest)))
            .font(.headline.weight(.regular))
            .fixedSize(horizontal: false, vertical: true)
    }
}

/// Why it cannot be answered here, what to do first, and where the answer stands.
struct PerriDecisionStatus: View {
    let card: PerriDecisionCardModel

    var body: some View {
        if let blocked = card.blockedLine { line(blocked).font(.subheadline).foregroundStyle(.secondary) }
        if let hint = card.hintLine { line(hint).font(.caption).foregroundStyle(.secondary) }
        if let status = card.statusLine { line(status).font(.subheadline.weight(.semibold)) }
    }

    private func line(_ text: String) -> some View {
        Text(verbatim: ApprovalBidi.forced(text))
            .fixedSize(horizontal: false, vertical: true)
            .accessibilityLabel(text)
    }
}

// MARK: - Answering

/// An answer that is asked twice, with the card it was tapped on: a card that changes under the question is
/// not what gets answered.
struct PerriAnswerToConfirm {
    let answer: PerriDecideAnswer
    let card: PerriDecisionCardModel
}

/// The answers of a decision, in the Mac's order. The only views that answer one.
struct PerriDecisionButtons: View {
    let card: PerriDecisionCardModel
    let answers: PerriAnswerStore
    let isDefault: Bool
    /// The question "against Perri's recommendation?" is up.
    @Binding var confirming: PerriAnswerToConfirm?

    var body: some View {
        VStack(spacing: 8) {
            ForEach(card.buttons, id: \.answer) { button in
                if button.isRecommended {
                    answerButton(button).buttonStyle(.borderedProminent)
                } else {
                    answerButton(button).buttonStyle(.bordered)
                }
            }
        }
        .confirmationDialog(
            ActCopy.perriAgainstTitle,
            isPresented: Binding(get: { confirming != nil }, set: { if !$0 { confirming = nil } }),
            titleVisibility: .visible
        ) {
            if let asked = confirming {
                Button(ActCopy.perriAgainstConfirm) {
                    answers.answer(asked.answer, on: asked.card, confirmed: true)
                    confirming = nil
                }
            }
            Button(ActCopy.perriAgainstCancel, role: .cancel) { confirming = nil }
        }
        .appCover(confirming != nil)
    }

    private func answerButton(_ button: PerriDecisionCardModel.Button) -> some View {
        Button {
            if answers.answer(button.answer, on: card) == .needsConfirmation {
                confirming = PerriAnswerToConfirm(answer: button.answer, card: card)
            }
        } label: {
            Text(verbatim: button.label).frame(maxWidth: .infinity)
        }
        .disabled(!button.isEnabled)
        .keyboardShortcut(isDefault && button.isRecommended ? .defaultAction : nil)
        .accessibilityHint(button.isRecommended ? ActCopy.perriRecommendedHint : "")
    }
}

// MARK: - Haptics

/// The haptics of the decisions, wherever in the app the operator is.
struct PerriDecisionHaptics: ViewModifier {
    @ObservedObject var answers: PerriAnswerStore

    func body(content: Content) -> some View {
        content.sensoryFeedback(trigger: answers.felt) { _, felt in
            felt.map { Self.feedback($0.event) }
        }
    }

    private static func feedback(_ event: PerriFeedback.DecisionEvent) -> SensoryFeedback {
        switch event {
        case .decisionReady: return .impact(weight: .light)
        case .posted:        return .success
        case .left:          return .impact(flexibility: .soft)
        case .notDone:       return .error
        }
    }
}
