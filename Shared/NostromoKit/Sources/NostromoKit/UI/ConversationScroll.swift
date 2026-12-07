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
