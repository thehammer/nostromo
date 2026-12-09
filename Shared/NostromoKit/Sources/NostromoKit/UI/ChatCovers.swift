// NostromoKit — ChatCovers.swift
//
// The one "a cover is up" source of a hosted chat. Everything the chat's views present over it (the
// attach popover, the Photos picker, a confirmation, a sheet or an alert) reports here while it is
// up, by a key of its own; `anyUp` is what the chat's approval cards' visible area is derived from
// (`ApprovalEndVisibility.cardArea`): while anything is up the card is given an empty area, so its
// read gate cannot count a second it was not seen. Memory only; no content.

import Combine

@MainActor
public final class ChatCovers: ObservableObject {
    @Published public private(set) var anyUp = false
    private var up: Set<String> = []

    public init() {}

    /// The cover `key` is up (or not). Idempotent per key.
    public func set(_ key: String, up isUp: Bool) {
        if isUp { up.insert(key) } else { up.remove(key) }
        let any = !up.isEmpty
        if anyUp != any { anyUp = any }
    }
}
