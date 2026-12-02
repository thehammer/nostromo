// Nostromo iOS — HostedChatComposer.swift
//
// The message box of an Act device on an accepted host: a field that grows to six lines, a Send
// button, a counter near the 8,000-character limit, and "Slash commands stay on <host>" for a
// slash command. Return inserts a newline (⌘Return sends from a hardware keyboard); nothing is
// ever sent on focus loss. The draft lives in `HostedChatActions` (kept per focus), so it
// survives a width-class change. This is the only view that may hold a text input (policy).

import SwiftUI
import NostromoKit

@MainActor
enum ComposerRules {
    /// The counter shows from here to the limit.
    static let counterFrom = 7_000

    static func scalarCount(_ text: String) -> Int { text.unicodeScalars.count }

    /// "7,450 / 8,000" near the limit, nil otherwise.
    static func counterText(for text: String) -> String? {
        let count = scalarCount(text)
        guard count >= counterFrom else { return nil }
        return "\(count) / \(HostedChatActions.maxScalars)"
    }

    /// The note under the box: a slash command stays on the host; too long cannot be sent.
    static func note(for text: String, host: String) -> String? {
        switch HostedChatActions.problem(with: text) {
        case .slashCommand?: return ActCopy.slashCommandsStay(host)
        case .tooLong?:      return ActCopy.tooLong
        default:             return nil
        }
    }

    /// Whether Send may be tapped: the Kit's own rule for the text.
    static func canSend(_ text: String) -> Bool { HostedChatActions.problem(with: text) == nil }
}

/// What stands in the box's place when the device may not send: nil when it may (or for Watch,
/// which shows nothing).
enum ComposerNotice {
    static func text(for availability: SendAvailability, deviceName: String, host: String,
                     actDisabledReason: String?, mismatch: Bool) -> String? {
        switch availability {
        case .ok, .watch:        return nil
        case .notAccepted:       return ActCopy.notAccepted(host: host, device: deviceName)
        case .focusClosed:       return ActCopy.focusClosed
        case .notCurrent:        return ActCopy.noConnection
        case .noAct:
            if mismatch { return ActCopy.anotherDeviceConfirmed }
            return actDisabledReason ?? ActCopy.noConnection
        }
    }
}

struct HostedChatComposer: View {
    @ObservedObject var actions: HostedChatActions
    let host: String

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(alignment: .bottom, spacing: 8) {
                TextField("Message", text: $actions.draft, axis: .vertical)
                    .lineLimit(1...6)
                    .textFieldStyle(.roundedBorder)
                Button {
                    _ = actions.send(text: actions.draft)
                } label: {
                    Label("Send", systemImage: "arrow.up.circle.fill")
                        .labelStyle(.iconOnly)
                        .font(.title2)
                }
                .keyboardShortcut(.return, modifiers: .command)
                .disabled(!ComposerRules.canSend(actions.draft))
            }
            HStack {
                if let note = ComposerRules.note(for: actions.draft, host: host) {
                    Text(note).foregroundStyle(.red)
                }
                Spacer(minLength: 0)
                if let counter = ComposerRules.counterText(for: actions.draft) {
                    Text(counter).foregroundStyle(.secondary)
                }
            }
            .font(.caption)
        }
        .padding(.horizontal)
        .padding(.vertical, 8)
        .frame(maxWidth: .infinity)
        .background(.bar)
    }
}
