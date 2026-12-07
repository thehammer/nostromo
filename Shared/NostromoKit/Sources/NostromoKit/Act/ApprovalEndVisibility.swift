// NostromoKit — ApprovalEndVisibility.swift
//
// "On screen" means on the device's screen. The end marker of a card's text counts as visible only
// when it is inside the card's own text box AND inside the visible area of the chat: the safe
// area minus the header, the keyboard and the composer (the chat's own frame). A short card partly below the visible chat, under the
// composer or the keyboard, or cut off in landscape is not read. Pure: frames in, answer out.
// All frames are in one coordinate space (the window's).

import CoreGraphics

public enum ApprovalEndVisibility {

    /// Whether the end marker (a zero-height frame under the last line) is inside both the text
    /// box and the visible area.
    public static func endIsVisible(marker: CGRect, textBox: CGRect, visibleArea: CGRect) -> Bool {
        guard !textBox.isEmpty, !visibleArea.isEmpty else { return false }
        func inside(_ box: CGRect) -> Bool {
            marker.minY >= box.minY - 1 && marker.minY <= box.maxY + 1
        }
        return inside(textBox) && inside(visibleArea)
    }
}
