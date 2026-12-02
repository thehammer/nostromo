// Nostromo iOS — OutgoingMessageRow.swift
//
// A message sent from this device: its bubble (his, right-aligned) with the one status the Kit
// gives it under it: Sending, Queued on <host>, Delivered, Taken back on <host>, or Not sent with a
// plain reason and Retry. The words come from `HostedChatActions.statusText(for:)`; nothing is
// re-derived here. A Not sent message has its text back in the box (Kit's rule).

import SwiftUI
import NostromoKit

struct OutgoingMessageRow: View {
    let message: OutgoingMessage
    @ObservedObject var actions: HostedChatActions

    var body: some View {
        VStack(alignment: .trailing, spacing: 4) {
            HStack {
                Spacer(minLength: 40)
                Text(message.text)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 8)
                    .background(Color.accentColor.opacity(0.15))
                    .clipShape(RoundedRectangle(cornerRadius: 12))
            }
            HStack(spacing: 8) {
                Text(actions.statusText(for: message))
                    .font(.caption)
                    .foregroundStyle(isNotSent ? Color.red : Color.secondary)
                if isNotSent {
                    Button(ActCopy.retry) { actions.retry(id: message.id) }
                        .font(.caption.weight(.semibold))
                        .buttonStyle(.bordered)
                        .controlSize(.mini)
                    Button("Dismiss") { actions.discard(id: message.id) }
                        .font(.caption)
                        .buttonStyle(.plain)
                        .foregroundStyle(.secondary)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .trailing)
        .accessibilityElement(children: .contain)
    }

    private var isNotSent: Bool {
        if case .notSent = message.state { return true }
        return false
    }

    /// The messages to draw: a delivered one is dropped once the host's transcript shows the turn it
    /// became (same text, sent from this device), so a message is never on screen twice.
    static func visible(_ messages: [OutgoingMessage], turns: [DaemonTurn], deviceName: String) -> [OutgoingMessage] {
        messages.filter { message in
            guard message.state == .delivered else { return true }
            return !turns.contains { turn in
                turn.sentFrom?.deviceName == deviceName
                    && (turn.userInput == message.text || turn.userParts.contains(message.text))
            }
        }
    }
}
