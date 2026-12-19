// NostromoKit — ApprovalEndVisibility.swift
//
// "On screen" means on the device's screen. The end marker of a card's text counts as visible only
// when it is inside the card's own text box AND inside the visible area of the chat: the safe
// area minus the header, the keyboard and the composer (the chat's own frame). A short card partly below the visible chat, under the
// composer or the keyboard, or cut off in landscape is not read. Pure: frames in, answer out.
// All frames are in one coordinate space (the window's).
//
// Fail closed: a visible area that is null, infinite or empty means NOT visible. The chat always
// supplies a real area (its own frame), and supplies an EMPTY one while anything it presents covers
// it (a popover, the Photos picker, a dialog): `cardArea(chat:latestButtonShown:coverUp:)`. So a
// card that arrives, or whose end is reached, under a cover is never read; once the cover is gone the
// end needs a full fresh second.

import CoreGraphics

public enum ApprovalEndVisibility {

    /// Whether the end marker (a zero-height frame under the last line) is inside both the text
    /// box and the visible area. A null, infinite or empty area is not visible.
    public static func endIsVisible(marker: CGRect, textBox: CGRect, visibleArea: CGRect) -> Bool {
        guard !visibleArea.isNull, !visibleArea.isInfinite, !visibleArea.isEmpty else { return false }
        guard !textBox.isEmpty else { return false }
        func inside(_ box: CGRect) -> Bool {
            marker.minY >= box.minY - 1 && marker.minY <= box.maxY + 1
                && marker.minX >= box.minX - 1 && marker.minX <= box.maxX + 1
        }
        return inside(textBox) && inside(visibleArea)
    }

    /// The area the chat hands its cards: empty while something the chat presents covers it,
    /// otherwise the chat's frame minus the strip under the "Latest" button while it shows.
    public static func cardArea(chat: CGRect, latestButtonShown: Bool, coverUp: Bool) -> CGRect {
        if coverUp { return .zero }
        return ConversationScroll.cardVisibleArea(chat: chat, latestButtonShown: latestButtonShown)
    }
}
