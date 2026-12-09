// Nostromo iOS — ChatCover.swift
//
// How a view inside a hosted chat says "something I present is covering the chat": `.chatCover(isUp)`
// next to its `.popover` / `.sheet` / `.photosPicker` / `.alert` / `.confirmationDialog`. It reports to
// the chat's one `ChatCovers` (Kit), from which the approval card's visible area is derived: while a
// cover is up the card is handed an empty area, so its read gate cannot count a second he did not
// see. Outside a hosted chat (no `ChatCovers` in the environment) it does nothing. Every cover in
// the hosted chat's view tree must be registered so (`tests/ios_policy/test_ios_act_view_rules.py`).

import SwiftUI
import NostromoKit

private struct ChatCoversKey: EnvironmentKey {
    static let defaultValue: ChatCovers? = nil
}

extension EnvironmentValues {
    /// The hosted chat's cover source; nil outside a hosted chat.
    var chatCovers: ChatCovers? {
        get { self[ChatCoversKey.self] }
        set { self[ChatCoversKey.self] = newValue }
    }
}

private struct ChatCoverReporter: ViewModifier {
    let isUp: Bool
    @Environment(\.chatCovers) private var covers
    @State private var key = UUID().uuidString

    func body(content: Content) -> some View {
        content
            .onAppear { covers?.set(key, up: isUp) }
            .onChange(of: isUp) { _, up in covers?.set(key, up: up) }
            .onDisappear { covers?.set(key, up: false) }
    }
}

extension View {
    /// Registers a cover this view presents with the hosted chat while `isUp`.
    func chatCover(_ isUp: Bool) -> some View {
        modifier(ChatCoverReporter(isUp: isUp))
    }
}
