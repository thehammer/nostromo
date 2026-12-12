// Nostromo iOS — OutgoingMessageRow.swift
//
// A message sent from this device: its bubble (his, right-aligned) with the one status the Kit
// gives it under it: Sending, Queued on <host>, Delivered, Taken back on <host>, or Not sent with a
// plain reason. The words come from `HostedChatActions.statusText(for:)`; which controls a Not sent
// message has comes from `OutgoingRow.controls` (Kit): Retry only where the Kit's `retry` would do
// something, Copy always (the only way to the text of a message that may have reached the host),
// and Dismiss, which asks first for a message that may have reached the host since it discards the
// text. A change of the status is announced to VoiceOver.

import SwiftUI
import NostromoKit
import UIKit
import UniformTypeIdentifiers

struct OutgoingMessageRow: View {
    let message: OutgoingMessage
    @ObservedObject var actions: HostedChatActions

    @State private var confirmingDismiss = false

    var body: some View {
        let controls = OutgoingRow.controls(for: message, canRetry: actions.canRetry(message))
        VStack(alignment: .trailing, spacing: 4) {
            if !message.images.isEmpty {
                HStack(spacing: 6) {
                    Spacer(minLength: 40)
                    ForEach(Array(message.images.enumerated()), id: \.offset) { _, image in
                        Image(decorative: image.thumbnail, scale: 1)
                            .resizable()
                            .scaledToFit()
                            .frame(height: 56)
                            .clipShape(RoundedRectangle(cornerRadius: 6))
                    }
                }
                .accessibilityHidden(true)
            }
            // A message that is only pictures has no bubble.
            if !(message.text == ActCopy.imageOnlyText && !message.images.isEmpty) {
                HStack {
                    Spacer(minLength: 40)
                    Text(message.text)
                        .padding(.horizontal, 12)
                        .padding(.vertical, 8)
                        .background(Color.accentColor.opacity(0.15))
                        .clipShape(RoundedRectangle(cornerRadius: 12))
                }
            }
            HStack(spacing: 8) {
                Text(actions.statusText(for: message))
                    .font(.caption)
                    .foregroundStyle(isNotSent ? Color.red : Color.secondary)
                if controls.showsRetry {
                    Button(ActCopy.retry) { actions.retry(id: message.id) }
                        .font(.caption.weight(.semibold))
                        .buttonStyle(.bordered)
                        .controlSize(.mini)
                }
                if controls.showsCopy {
                    Button(ActCopy.copy) { copyText() }
                        .font(.caption)
                        .buttonStyle(.plain)
                        .foregroundStyle(Color.accentColor)
                }
                if isNotSent {
                    Button(ActCopy.dismiss) {
                        if controls.dismissNeedsConfirmation { confirmingDismiss = true } else { actions.discard(id: message.id) }
                    }
                    .font(.caption)
                    .buttonStyle(.plain)
                    .foregroundStyle(.secondary)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .trailing)
        .accessibilityElement(children: .contain)
        .accessibilityLabel(message.images.isEmpty ? "" : ImageTrayWords.rowLabel(
            count: message.images.count, status: actions.statusText(for: message)))
        .onChange(of: message.state) { _, _ in
            AccessibilityNotification.Announcement(actions.statusText(for: message)).post()
        }
        .confirmationDialog(ActCopy.discardTitle, isPresented: $confirmingDismiss, titleVisibility: .visible) {
            Button(ActCopy.dismiss, role: .destructive) { actions.discard(id: message.id) }
            Button(ActCopy.keep, role: .cancel) {}
        } message: {
            Text(ActCopy.discardMayHaveReached(actions.host))
        }
        // The dialog covers the chat: an approval card under it is not being read.
        .chatCover(confirmingDismiss)
    }

    private var isNotSent: Bool {
        if case .notSent = message.state { return true }
        return false
    }

    /// The explicit Copy action, the only place a message's text goes on the pasteboard. Local to
    /// this device (no Universal Clipboard) and gone after two minutes.
    private func copyText() {
        UIPasteboard.general.setItems([[UTType.utf8PlainText.identifier: message.text]],
                                      options: [.localOnly: true, .expirationDate: Date().addingTimeInterval(120)])
    }
}
