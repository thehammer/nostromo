// NostromoKit — ConversationScroll.swift
//
// Two small decisions for the hosted chat's "Latest" button. Pure, CoreGraphics only; nothing here
// knows about cards, the read gate or the chat's actions.
//   * the visible area handed to approval cards while the button shows: the strip under the button
//     is not on screen for reading purposes, so a card's last line under it never counts;
//   * the "something arrived below" dot: it shows once content arrived while the chat was not at the
//     bottom, and clears at the bottom.

import CoreGraphics

public enum ConversationScroll {

    /// The button's height (44) plus its bottom padding (2 x 12).
    public static let latestButtonReserve: CGFloat = 68

    /// The chat's area, minus a full-width strip of `latestButtonReserve` at the bottom while the
    /// button shows. `.null` in, `.null` out; never larger than `chat`.
    public static func cardVisibleArea(chat: CGRect, latestButtonShown: Bool) -> CGRect {
        guard latestButtonShown, !chat.isNull else { return chat }
        let reserve = min(latestButtonReserve, chat.height)
        return chat.divided(atDistance: reserve, from: .maxYEdge).remainder
    }

    /// What the transcript ends with, enough to tell "content was appended" from "something else changed".
    public struct Tail: Equatable {
        public var turnCount: Int
        public var lastTurnId: String?
        public var lastTurnBlockCount: Int
        public var stallCount: Int
        public var messageCount: Int

        public init(turnCount: Int, lastTurnId: String?, lastTurnBlockCount: Int, stallCount: Int, messageCount: Int) {
            self.turnCount = turnCount
            self.lastTurnId = lastTurnId
            self.lastTurnBlockCount = lastTurnBlockCount
            self.stallCount = stallCount
            self.messageCount = messageCount
        }
    }

    /// True when `new` has content `old` did not: a new turn, a new block in the same last turn, a new
    /// approval card, or a new message. A status-only change (same tail) is not content.
    public static func appended(from old: Tail, to new: Tail) -> Bool {
        if new.turnCount > old.turnCount { return true }
        if new.turnCount == old.turnCount, new.lastTurnId == old.lastTurnId,
           new.lastTurnBlockCount > old.lastTurnBlockCount { return true }
        return new.stallCount > old.stallCount || new.messageCount > old.messageCount
    }

    /// Whether the "new below" dot should be raised for a tail change. Never at the bottom.
    public static func showsDot(from old: Tail, to new: Tail, atBottom: Bool) -> Bool {
        !atBottom && appended(from: old, to: new)
    }

    public struct LatestMarker: Equatable {
        private var arrivedBelow = false

        public init() {}

        /// New content arrived (a turn, a message); `atBottom` is where the chat stood.
        public mutating func contentArrived(atBottom: Bool) {
            if !atBottom { arrivedBelow = true }
        }

        public mutating func reachedBottom() { arrivedBelow = false }

        public var showsDot: Bool { arrivedBelow }
    }
}
