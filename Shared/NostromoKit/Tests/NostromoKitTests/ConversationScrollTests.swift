// NostromoKit — ConversationScrollTests.swift
//
// "The Latest button never costs an approval its read." What these guard (`ConversationScroll`):
//   * `cardVisibleArea`: while the Latest button shows, the area approval cards are measured against
//     is the chat minus a full-width strip of `latestButtonReserve` (68) at the bottom; with the button
//     hidden it is the chat itself; it is never larger than the chat (a chat shorter than the strip
//     leaves nothing), and a null chat stays null;
//   * `LatestMarker`: the dot shows once something arrived while the chat was NOT at the bottom, clears
//     when the bottom is reached, and an arrival while at the bottom never shows it;
//   * the interplay with the read gate (`ReadToEndGate` + `ApprovalEndVisibility`, used here exactly as
//     they are, read-only): an end marker under the button is not visible, so it is not read; a jump to
//     the latest content that makes a card's end visible still needs the full second from the moment
//     it became visible; a covered or re-covered end restarts the second; a card whose text is taller
//     than its 260pt box is only readable by scrolling the box itself.
//
// Nothing in `ConversationScroll` calls the gate or knows about cards: it hands out a rectangle and a
// flag, and the view hands the rectangle to the cards. The policy scan
// (`tests/ios_policy/test_ios_conversation_rules.py`) covers the view side of that.
//
// Time is passed in as ContinuousClock instants offset by hand; nothing sleeps.

import XCTest
import CoreGraphics
@testable import NostromoKit

final class ConversationScrollTests: XCTestCase {

    private let reserve = ConversationScroll.latestButtonReserve

    // A 400 x 600 chat from y = 100 to y = 700 (window coordinates).
    private let chat = CGRect(x: 0, y: 100, width: 400, height: 600)

    // MARK: - The strip under the button

    func testTheButtonReservesSixtyEightPoints() {
        XCTAssertEqual(ConversationScroll.latestButtonReserve, 68)
    }

    func testWhileTheButtonShowsTheBottomStripIsNotVisibleAreaAndItIsFullWidth() {
        let area = ConversationScroll.cardVisibleArea(chat: chat, latestButtonShown: true)

        XCTAssertEqual(area.minX, chat.minX)
        XCTAssertEqual(area.width, chat.width, "the strip is full width, so nothing is trimmed from the sides")
        XCTAssertEqual(area.minY, chat.minY)
        XCTAssertEqual(area.maxY, chat.maxY - reserve)
    }

    func testWithTheButtonHiddenTheVisibleAreaIsTheChat() {
        XCTAssertEqual(ConversationScroll.cardVisibleArea(chat: chat, latestButtonShown: false), chat)
    }

    func testANullChatStaysNullWhetherOrNotTheButtonShows() {
        XCTAssertTrue(ConversationScroll.cardVisibleArea(chat: .null, latestButtonShown: true).isNull)
        XCTAssertTrue(ConversationScroll.cardVisibleArea(chat: .null, latestButtonShown: false).isNull)
    }

    func testTheVisibleAreaIsNeverLargerThanTheChat() {
        let chats = [
            chat,
            CGRect(x: 10, y: 0, width: 320, height: 68),       // exactly the strip
            CGRect(x: 10, y: 0, width: 320, height: 40),       // shorter than the strip
            CGRect(x: -5, y: -20, width: 100, height: 1),
            CGRect(x: 0, y: 0, width: 100, height: 0),
        ]
        for chat in chats {
            for shown in [true, false] {
                let area = ConversationScroll.cardVisibleArea(chat: chat, latestButtonShown: shown)
                XCTAssertLessThanOrEqual(area.height, chat.height, "\(chat) shown=\(shown)")
                XCTAssertLessThanOrEqual(area.width, chat.width, "\(chat) shown=\(shown)")
                XCTAssertGreaterThanOrEqual(area.minY, chat.minY, "\(chat) shown=\(shown)")
                XCTAssertLessThanOrEqual(area.maxY, chat.maxY, "\(chat) shown=\(shown)")
            }
        }
    }

    func testAChatShorterThanTheStripLeavesNothingToRead() {
        let tiny = CGRect(x: 0, y: 0, width: 320, height: 40)
        let area = ConversationScroll.cardVisibleArea(chat: tiny, latestButtonShown: true)
        let marker = CGRect(x: 0, y: 20, width: 320, height: 0)

        XCTAssertTrue(area.isEmpty)
        XCTAssertFalse(ApprovalEndVisibility.endIsVisible(marker: marker, textBox: tiny, visibleArea: area))
    }

    // MARK: - The dot on the button

    func testTheDotIsOffUntilSomethingArrivesBelow() {
        XCTAssertFalse(ConversationScroll.LatestMarker().showsDot)
    }

    func testContentArrivingWhileAwayFromTheBottomShowsTheDot() {
        var marker = ConversationScroll.LatestMarker()

        marker.contentArrived(atBottom: false)

        XCTAssertTrue(marker.showsDot)
    }

    func testContentArrivingAtTheBottomNeverShowsTheDot() {
        var marker = ConversationScroll.LatestMarker()

        marker.contentArrived(atBottom: true)
        marker.contentArrived(atBottom: true)

        XCTAssertFalse(marker.showsDot)
    }

    func testReachingTheBottomClearsTheDot() {
        var marker = ConversationScroll.LatestMarker()
        marker.contentArrived(atBottom: false)

        marker.reachedBottom()

        XCTAssertFalse(marker.showsDot)
    }

    func testTheDotStaysOnWhileMoreArrivesAndAnArrivalAtTheBottomDoesNotClearItOrShowItAgain() {
        var marker = ConversationScroll.LatestMarker()
        marker.contentArrived(atBottom: false)
        marker.contentArrived(atBottom: false)
        XCTAssertTrue(marker.showsDot)

        marker.reachedBottom()
        marker.contentArrived(atBottom: true)
        XCTAssertFalse(marker.showsDot, "cleared at the bottom; an arrival there does not bring it back")

        marker.contentArrived(atBottom: false)
        XCTAssertTrue(marker.showsDot, "it comes back for the next arrival while away")
    }

    // MARK: - The read gate and the button

    private let t0 = ContinuousClock.now
    private func after(_ seconds: Double) -> ContinuousClock.Instant { t0 + .milliseconds(Int(seconds * 1000)) }

    private func appeared(_ digest: String = "d1", at instant: ContinuousClock.Instant? = nil) -> ReadToEndGate {
        var gate = ReadToEndGate()
        gate.cardAppeared(digest: digest, at: instant ?? t0)
        return gate
    }

    /// A zero-height end marker at `y` across the card's width.
    private func marker(y: CGFloat) -> CGRect { CGRect(x: 0, y: y, width: 400, height: 0) }

    /// A short card whose text box ends at the chat's bottom edge (700).
    private let shortCardBox = CGRect(x: 0, y: 400, width: 400, height: 300)

    /// (a) The end marker inside the strip under the button is not on screen while the button shows,
    /// and is when it is hidden.
    func testAnEndMarkerUnderTheButtonIsNotVisibleWhileTheButtonShows() {
        let underTheButton = marker(y: 660)       // inside the 632...700 strip
        let shown = ConversationScroll.cardVisibleArea(chat: chat, latestButtonShown: true)
        let hidden = ConversationScroll.cardVisibleArea(chat: chat, latestButtonShown: false)

        XCTAssertFalse(ApprovalEndVisibility.endIsVisible(marker: underTheButton, textBox: shortCardBox, visibleArea: shown))
        XCTAssertTrue(ApprovalEndVisibility.endIsVisible(marker: underTheButton, textBox: shortCardBox, visibleArea: hidden))
    }

    func testAnEndMarkerAboveTheButtonIsVisibleWhetherOrNotTheButtonShows() {
        let above = marker(y: 600)
        let shown = ConversationScroll.cardVisibleArea(chat: chat, latestButtonShown: true)

        XCTAssertTrue(ApprovalEndVisibility.endIsVisible(marker: above, textBox: shortCardBox, visibleArea: shown))
    }

    /// (b) A jump that brings a short card's end into view does not read it: the second still has to
    /// pass from the moment the end became visible.
    func testAJumpThatMakesAShortCardsEndVisibleDoesNotMakeItReadBeforeASecond() {
        var gate = appeared("d1", at: t0)
        let area = ConversationScroll.cardVisibleArea(chat: chat, latestButtonShown: false)
        XCTAssertTrue(ApprovalEndVisibility.endIsVisible(marker: marker(y: 660), textBox: shortCardBox, visibleArea: area))

        gate.endBecameVisible(digest: "d1", at: after(2))     // the jump lands

        XCTAssertFalse(gate.isRead(digest: "d1", at: after(2)))
        XCTAssertFalse(gate.isRead(digest: "d1", at: after(2.9)))
        XCTAssertTrue(gate.isRead(digest: "d1", at: after(2) + ReadToEndGate.readFor))
    }

    /// (b) An end visible for 0.9 s and then covered (the button came up under it) is not read.
    func testAnEndVisibleForLessThanASecondThenCoveredIsNotRead() {
        var gate = appeared("d1", at: t0)
        gate.endBecameVisible(digest: "d1", at: t0)

        gate.endLeftScreen(digest: "d1", at: after(0.9))

        XCTAssertFalse(gate.isRead(digest: "d1", at: after(0.9)))
        XCTAssertFalse(gate.isRead(digest: "d1", at: after(5)))
        XCTAssertFalse(gate.isRead(digest: "d1", at: after(600)))
    }

    /// (d) The second counts only from when the end became visible, never from before a jump: a card
    /// that appeared long before, whose end was hidden and then shown, is unread 0.9 s after the show.
    func testTheSecondCountsFromWhenTheEndBecameVisibleNotFromWhenTheCardAppeared() {
        var gate = appeared("d1", at: t0)
        gate.geometryReported(digest: "d1")                   // the card has been on screen, end hidden

        gate.endBecameVisible(digest: "d1", at: after(30))    // the jump shows the end 30 s later

        XCTAssertFalse(gate.isRead(digest: "d1", at: after(30)))
        XCTAssertFalse(gate.isRead(digest: "d1", at: after(30.9)))
        XCTAssertTrue(gate.isRead(digest: "d1", at: after(31)))
    }

    /// (e) A jump that hides the end and shows it again restarts the second rather than resuming it.
    func testAJumpThatHidesAndReshowsTheEndRestartsTheSecond() {
        var gate = appeared("d1", at: t0)
        gate.endBecameVisible(digest: "d1", at: t0)
        gate.endLeftScreen(digest: "d1", at: after(0.6))      // 0.6 s seen, then the jump hides it
        gate.endBecameVisible(digest: "d1", at: after(2))     // and shows it again

        XCTAssertFalse(gate.isRead(digest: "d1", at: after(2.5)), "0.6 + 0.5 would be over a second if it resumed")
        XCTAssertFalse(gate.isRead(digest: "d1", at: after(2.9)))
        XCTAssertTrue(gate.isRead(digest: "d1", at: after(3)))
    }

    /// (f) A card whose request text is taller than its 260pt text box: the end marker sits below the
    /// box until the box itself is scrolled, so it is not visible however much of the chat is.
    func testATallCardsEndIsOnlyVisibleWhenItsOwnTextBoxIsScrolledToIt() {
        let textBox = CGRect(x: 0, y: 200, width: 400, height: 260)     // 200...460
        let wholeChatVisible = CGRect(x: 0, y: 0, width: 400, height: 1000)
        let wholeChatMinusButton = ConversationScroll.cardVisibleArea(chat: wholeChatVisible, latestButtonShown: true)

        let endBelowTheBox = marker(y: 900)                              // the text runs on past the box
        XCTAssertFalse(ApprovalEndVisibility.endIsVisible(marker: endBelowTheBox, textBox: textBox, visibleArea: wholeChatVisible))
        XCTAssertFalse(ApprovalEndVisibility.endIsVisible(marker: endBelowTheBox, textBox: textBox, visibleArea: wholeChatMinusButton))

        let endInsideTheBox = marker(y: 440)                             // the box was scrolled to its end
        XCTAssertTrue(ApprovalEndVisibility.endIsVisible(marker: endInsideTheBox, textBox: textBox, visibleArea: wholeChatVisible))
    }

    // MARK: - The dot means appended content

    private func tail(turns: Int = 1, last: String? = "t1", blocks: Int = 1, stalls: Int = 0, messages: Int = 0)
        -> ConversationScroll.Tail {
        .init(turnCount: turns, lastTurnId: last, lastTurnBlockCount: blocks, stallCount: stalls, messageCount: messages)
    }

    func testANewTurnRaisesTheDotWhenNotAtBottom() {
        XCTAssertTrue(ConversationScroll.showsDot(from: tail(), to: tail(turns: 2, last: "t2"), atBottom: false))
    }

    func testANewBlockInTheLastTurnRaisesTheDot() {
        XCTAssertTrue(ConversationScroll.showsDot(from: tail(), to: tail(blocks: 2), atBottom: false))
    }

    func testANewApprovalCardOrMessageRaisesTheDot() {
        XCTAssertTrue(ConversationScroll.showsDot(from: tail(), to: tail(stalls: 1), atBottom: false))
        XCTAssertTrue(ConversationScroll.showsDot(from: tail(), to: tail(messages: 1), atBottom: false))
    }

    func testAStatusOnlyChangeRaisesNoDot() {
        XCTAssertFalse(ConversationScroll.showsDot(from: tail(), to: tail(), atBottom: false))
        XCTAssertFalse(ConversationScroll.showsDot(from: tail(turns: 2, last: "t2"), to: tail(turns: 1), atBottom: false))
        XCTAssertFalse(ConversationScroll.showsDot(from: tail(messages: 1), to: tail(messages: 0), atBottom: false))
    }

    func testAtTheBottomThereIsNeverADot() {
        XCTAssertFalse(ConversationScroll.showsDot(from: tail(), to: tail(turns: 2, last: "t2", stalls: 1, messages: 1), atBottom: true))
    }
}
