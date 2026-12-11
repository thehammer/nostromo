// NostromoKit — ConversationScroll.swift
//
// Two small decisions for the hosted chat's "Latest" button. Pure, CoreGraphics only; nothing here
// knows about cards, the read gate or the chat's actions.
//   * the visible area handed to approval cards while the button shows: the strip under the button
//     is not on screen for reading purposes, so a card's last line under it never counts;
//   * the "something arrived below" dot: it shows once content arrived while the chat was not at the
//     bottom, and clears at the bottom;
//   * where the visible rect sits against the content (at the end, above it, or past it: the blank
//     screen) and how many corrective scrolls may run for the blank state before it stops.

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

    // MARK: - Where the chat stands

    /// How far (pt) the content's bottom may sit from the visible rect's bottom and still count as the end.
    /// The transcript's own bottom padding (16) fits inside it.
    public static let endSlack: CGFloat = 24

    public enum Place: Equatable {
        /// The content's bottom is at the visible bottom (within `endSlack`), or the content is shorter than the viewport.
        case atEnd
        /// Content continues below the visible rect: a person scrolled up.
        case above
        /// The content is taller than the viewport and its bottom sits above the visible bottom: the blank screen.
        case pastEnd
    }

    /// Both rects in the same coordinate space. Empty or null input is `.atEnd`: no data never triggers a correction.
    public static func place(content: CGRect, visible: CGRect) -> Place {
        guard !content.isNull, !visible.isNull, !content.isEmpty, !visible.isEmpty else { return .atEnd }
        guard content.height > visible.height else { return .atEnd }
        let below = content.maxY - visible.maxY
        if below > endSlack { return .above }
        if below < -endSlack { return .pastEnd }
        return .atEnd
    }

    /// Whether the chat follows the newest content (automatic scrolls, no Latest button): everywhere but above.
    public static func follows(_ place: Place) -> Bool { place != .above }

    /// How many corrective scrolls may run in a row for `.pastEnd` without the place returning to `.atEnd`.
    public static let maxCorrections = 3

    /// The next step for the blank-screen state: whether to scroll now and the new count of corrections in a row.
    /// `.atEnd` and `.above` reset the count; `.pastEnd` scrolls until the bound, then waits for the place to change.
    public static func correction(for place: Place, done: Int) -> (scroll: Bool, done: Int) {
        guard place == .pastEnd else { return (false, 0) }
        guard done < maxCorrections else { return (false, done) }
        return (true, done + 1)
    }
}
