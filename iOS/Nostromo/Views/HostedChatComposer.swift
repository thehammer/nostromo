// Nostromo iOS — HostedChatComposer.swift
//
// The message box of an Act device on an accepted host: a field that grows to six lines, a Send
// button, a counter near the 8,000-character limit, and "Slash commands stay on <host>" for a
// slash command. Return inserts a newline (⌘Return sends from a hardware keyboard, only while this
// field has focus); nothing is ever sent on focus loss. Send is off while a send of this box is
// unlocking, signing or going out, and while the Face ID prompt is up, so a second tap can never
// make a second message (the Kit refuses it too). What the rules are lives in `ComposerRules`
// (Kit); the draft lives in `HostedChatActions` (kept per focus), so it survives a width-class
// change. The attach button and the picture tray are their own views (`ComposerAttachButton`,
// `ComposerImageTray`); pictures wait in `HostedChatActions.imageTray` and go with Send. This is the
// only view that may hold a text input (policy).

import SwiftUI
import NostromoKit

struct HostedChatComposer: View {
    @ObservedObject var actions: HostedChatActions
    let host: String
    /// What the host last said it may do with content: pictures are offered only on a personal one.
    let hostEgress: HostEgress?

    @FocusState private var focused: Bool
    /// What the phone says about a picture it could not take, until the next one is.
    @State private var attachNotice: String?

    var body: some View {
        let sendEnabled = ComposerRules.sendEnabled(draft: actions.draft,
                                                    hasImages: !actions.imageTray.isEmpty,
                                                    picturesSendable: actions.trayProblem == nil,
                                                    sendInFlight: actions.sendInFlight,
                                                    unlocking: actions.isUnlocking,
                                                    sourceLine: actions.sourceHostLine)
        // What would go (his text and the pictures' source line): the note and the counter speak of it.
        let outgoing = actions.outgoingText
        VStack(alignment: .leading, spacing: 4) {
            ComposerImageTray(actions: actions)
            HStack(alignment: .bottom, spacing: 8) {
                ComposerAttachButton(actions: actions, hostEgress: hostEgress, notice: $attachNotice)
                TextField("Message", text: $actions.draft, axis: .vertical)
                    .lineLimit(1...6)
                    .textFieldStyle(.roundedBorder)
                    .focused($focused)
                Button {
                    _ = actions.send(text: actions.draft)
                } label: {
                    Label("Send", systemImage: "arrow.up.circle.fill")
                        .labelStyle(.iconOnly)
                        .font(.title2)
                }
                // ⌘Return belongs to this box: another field in the window must not trigger it.
                .keyboardShortcut(focused ? KeyboardShortcut(.return, modifiers: .command) : nil)
                .disabled(!sendEnabled)
            }
            HStack {
                if let note = ComposerRules.note(for: outgoing, host: host) {
                    Text(note).foregroundStyle(.red)
                } else if let attachNotice {
                    Text(attachNotice).foregroundStyle(.red)
                }
                Spacer(minLength: 0)
                if let counter = ComposerRules.counterText(for: outgoing) {
                    Text(counter).foregroundStyle(.secondary)
                }
            }
            .font(.caption)
        }
        .padding(.horizontal)
        .padding(.vertical, 8)
        .frame(maxWidth: .infinity)
        .background(.bar)
        .onChange(of: attachNotice) { _, notice in
            if let notice { AccessibilityNotification.Announcement(notice).post() }
        }
    }
}
