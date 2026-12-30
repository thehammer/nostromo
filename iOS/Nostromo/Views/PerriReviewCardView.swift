// Nostromo iOS — PerriReviewCardView.swift
//
// The review card of one Mac in the Perri tab: what Perri's review there is doing, and Start review where
// this device may start one. Every word and the rule for the button come from `PerriReviewCardModel` (Kit);
// this file only draws them. A review starts from one place, the button's action (`tests/ios_policy`).

import SwiftUI
import NostromoKit

struct PerriReviewCardView: View {
    let host: String

    @EnvironmentObject private var store: DaemonStore
    /// Observed here because `DaemonStore` does not republish them: the card changes with this phone's own
    /// tap, and with what this device may do.
    @ObservedObject var starts: PerriStartStore
    @ObservedObject var act: DeviceActStore

    var body: some View {
        if let card = store.perriReviewCard(host: host, primaryName: HostNames.primary) {
            VStack(alignment: .leading, spacing: 10) {
                VStack(alignment: .leading, spacing: 4) {
                    ForEach(Array(card.lines.enumerated()), id: \.offset) { _, line in
                        lineView(line)
                    }
                }
                .accessibilityElement(children: .ignore)
                .accessibilityLabel(card.accessibilityLabel)

                controlView(card.control)
            }
            .padding(.vertical, 4)
            .opacity(card.lines.contains { $0.kind == .lastKnown } ? 0.55 : 1)
            // Only this Mac's attempt: another card feels its own.
            .sensoryFeedback(trigger: PerriFeedback.Snapshot(attempts: starts.attempts[host].map { [$0] } ?? [])) { old, new in
                switch PerriFeedback.event(from: old, to: new) {
                case .runStarted: return .success
                case .notStarted: return .error
                case nil:         return nil
                }
            }
        }
    }

    private func lineView(_ line: PerriReviewCardModel.Line) -> some View {
        Text(line.text)
            .font(line.kind == .status ? .headline : .subheadline)
            .foregroundStyle(style(line.kind))
            .fixedSize(horizontal: false, vertical: true)
    }

    private func style(_ kind: PerriReviewCardModel.Line.Kind) -> Color {
        switch kind {
        case .status:                       return .primary
        case .notStarted:                   return .red
        case .detail, .blocked, .lastKnown: return .secondary
        }
    }

    @ViewBuilder
    private func controlView(_ control: PerriReviewCardModel.Control) -> some View {
        switch control {
        case .none:
            EmptyView()
        case .starting:
            // The line above already says it is starting.
            ProgressView().accessibilityHidden(true)
        case .start(let isEnabled):
            Button(ActCopy.perriStart) {
                store.startPerriReview(host: host, primaryName: HostNames.primary)
            }
            .buttonStyle(.borderedProminent)
            .disabled(!isEnabled)
            .accessibilityLabel(ActCopy.perriStartSpoken(host: host))
        }
    }
}
