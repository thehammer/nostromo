// NostromoKit — ChatCovers.swift
//
// The one "a cover is up" source of a hosted chat. Everything the chat's views present over it (the
// attach popover, the Photos picker, a confirmation, a sheet or an alert) reports here while it is
// up, by a key of its own; `anyUp` is what the chat's approval cards' visible area is derived from
// (`ApprovalEndVisibility.cardArea`): while anything is up the card is given an empty area, so its
// read gate cannot count a second it was not seen. Memory only; no content.
//
// The app keeps one more instance for what it presents ABOVE every chat (the decision sheet, the Act
// grant sheet, a tapped notification's sheet, the pairing cover, Settings, a confirmation in a banner
// beside the chat). A chat is covered when either is up: `coverUp(chat:app:)`.

import Combine

@MainActor
public final class ChatCovers: ObservableObject {
    @Published public private(set) var anyUp = false
    private var up: Set<String> = []

    public init() {}

    /// Whether a hosted chat is covered: by something it presents itself (`chat`) or by something the
    /// app presents above it (`app`). Either one alone covers it.
    public nonisolated static func coverUp(chat: Bool, app: Bool) -> Bool {
        chat || app
    }

    /// The cover `key` is up (or not). Idempotent per key.
    public func set(_ key: String, up isUp: Bool) {
        if isUp { up.insert(key) } else { up.remove(key) }
        let any = !up.isEmpty
        if anyUp != any { anyUp = any }
    }
}
