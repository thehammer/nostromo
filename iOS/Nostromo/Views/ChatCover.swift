// Nostromo iOS — ChatCover.swift
//
// How a view says "something I present is covering the chat". Two registries of the same kind
// (`ChatCovers`, Kit):
//   * `.chatCover(isUp)`, next to a `.popover` / `.sheet` / `.photosPicker` / `.alert` /
//     `.confirmationDialog` inside a hosted chat: reports to that chat's own `ChatCovers`;
//   * `.appCover(isUp)`, next to a presentation ABOVE every chat (the root's sheets, covers and alerts,
//     and a confirmation in a banner drawn beside the chat): reports to the app's one `ChatCovers`,
//     owned by `RootView`, which hands every chat the read-only fact `\.appCoverUp`.
// The chat ORs the two (`ChatCovers.coverUp(chat:app:)`) into the area it gives its approval cards:
// while either is up a card is handed an empty area, so its read gate cannot count a second he did
// not see, and once the cover is gone the end needs a full fresh second. Outside a registry (none in
// the environment) a reporter does nothing. Every cover must be registered so
// (`tests/ios_policy/test_ios_act_view_rules.py`).

import SwiftUI
import NostromoKit

private struct ChatCoversKey: EnvironmentKey {
    static let defaultValue: ChatCovers? = nil
}

private struct AppCoversKey: EnvironmentKey {
    static let defaultValue: ChatCovers? = nil
}

private struct AppCoverUpKey: EnvironmentKey {
    static let defaultValue = false
}

extension EnvironmentValues {
    /// The hosted chat's cover source; nil outside a hosted chat.
    var chatCovers: ChatCovers? {
        get { self[ChatCoversKey.self] }
        set { self[ChatCoversKey.self] = newValue }
    }

    /// The app's cover source (what it presents above every chat); set once, by `RootView`.
    var appCovers: ChatCovers? {
        get { self[AppCoversKey.self] }
        set { self[AppCoversKey.self] = newValue }
    }

    /// Read-only: the app is presenting something over its content (`appCovers.anyUp`).
    var appCoverUp: Bool {
        get { self[AppCoverUpKey.self] }
        set { self[AppCoverUpKey.self] = newValue }
    }
}

private struct CoverReporter: ViewModifier {
    let isUp: Bool
    @Environment private var covers: ChatCovers?
    @State private var key = UUID().uuidString

    init(isUp: Bool, registry: KeyPath<EnvironmentValues, ChatCovers?>) {
        self.isUp = isUp
        _covers = Environment(registry)
    }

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
        modifier(CoverReporter(isUp: isUp, registry: \.chatCovers))
    }

    /// Registers a cover the app presents above every chat while `isUp`. Pass the same state the
    /// presentation's binding reads, so the fact cannot be true without the cover or false with it.
    func appCover(_ isUp: Bool) -> some View {
        modifier(CoverReporter(isUp: isUp, registry: \.appCovers))
    }
}
