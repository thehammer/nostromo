// NostromoKit — ConversationPlaceTests.swift
//
// Where the visible rect sits against the transcript (`ConversationScroll.place`) and the bound on
// corrective scrolls for the blank-screen state (`ConversationScroll.correction`). Pure; no time, no screen.

import XCTest
import CoreGraphics
@testable import NostromoKit

final class ConversationPlaceTests: XCTestCase {

    private let slack = ConversationScroll.endSlack
    // A 400 x 600 viewport at y = 100 (global), bottom at 700.
    private let visible = CGRect(x: 0, y: 100, width: 400, height: 600)

    /// Content `height` tall whose bottom sits `delta` below the viewport's bottom.
    private func content(height: CGFloat, bottomBelow delta: CGFloat) -> CGRect {
        CGRect(x: 0, y: visible.maxY + delta - height, width: 400, height: height)
    }

    func testShortContentSettledInsideTheViewportIsAtEnd() {
        // Resting at the top of the viewport.
        XCTAssertEqual(ConversationScroll.place(content: content(height: 200, bottomBelow: -400), visible: visible), .atEnd)
        // Bottom-anchored inside the viewport.
        XCTAssertEqual(ConversationScroll.place(content: content(height: 200, bottomBelow: 0), visible: visible), .atEnd)
        XCTAssertEqual(ConversationScroll.place(content: content(height: 200, bottomBelow: -300), visible: visible), .atEnd)
    }

    // Deliberately changed: equal height with the bottom 500 pt up used to be `.atEnd`; its top is 500 pt above
    // the viewport's top, so the screen is blank and the place is `.pastEnd`.
    func testShortContentWithItsTopFarAboveTheViewportIsPastEnd() {
        XCTAssertEqual(ConversationScroll.place(content: content(height: 600, bottomBelow: -500), visible: visible), .pastEnd)
        XCTAssertEqual(ConversationScroll.place(content: content(height: 200, bottomBelow: -900), visible: visible), .pastEnd)
    }

    func testShortContentWithItsTopAboveTheViewportByTheSlackOrLess() {
        let topAbove = { (d: CGFloat) in CGRect(x: 0, y: self.visible.minY - d, width: 400, height: 200) }
        XCTAssertEqual(ConversationScroll.place(content: topAbove(slack), visible: visible), .atEnd)
        XCTAssertEqual(ConversationScroll.place(content: topAbove(slack + 1), visible: visible), .pastEnd)
        XCTAssertEqual(ConversationScroll.place(content: topAbove(1), visible: visible), .atEnd)
    }

    func testShortContentWithItsTopBelowTheViewportTopIsAtEnd() {
        XCTAssertEqual(ConversationScroll.place(content: CGRect(x: 0, y: 300, width: 400, height: 100), visible: visible), .atEnd)
    }

    func testBottomWithinTheSlackIsAtEnd() {
        for delta in [CGFloat(0), 16, -16, 1, -1] {
            XCTAssertEqual(ConversationScroll.place(content: content(height: 2000, bottomBelow: delta), visible: visible), .atEnd, "\(delta)")
        }
    }

    func testContentContinuingBelowIsAbove() {
        XCTAssertEqual(ConversationScroll.place(content: content(height: 2000, bottomBelow: 800), visible: visible), .above)
    }

    func testBottomFarAboveTheViewportBottomWithTallContentIsPastEnd() {
        XCTAssertEqual(ConversationScroll.place(content: content(height: 2000, bottomBelow: -600), visible: visible), .pastEnd)
    }

    func testExactlyAtTheSlackBoundaryOnBothSides() {
        XCTAssertEqual(ConversationScroll.place(content: content(height: 2000, bottomBelow: slack), visible: visible), .atEnd)
        XCTAssertEqual(ConversationScroll.place(content: content(height: 2000, bottomBelow: slack + 1), visible: visible), .above)
        XCTAssertEqual(ConversationScroll.place(content: content(height: 2000, bottomBelow: -slack), visible: visible), .atEnd)
        XCTAssertEqual(ConversationScroll.place(content: content(height: 2000, bottomBelow: -slack - 1), visible: visible), .pastEnd)
    }

    func testNoDataIsAtEnd() {
        let tall = content(height: 2000, bottomBelow: -600)
        XCTAssertEqual(ConversationScroll.place(content: .zero, visible: .zero), .atEnd)
        XCTAssertEqual(ConversationScroll.place(content: tall, visible: .zero), .atEnd)
        XCTAssertEqual(ConversationScroll.place(content: .zero, visible: visible), .atEnd)
        XCTAssertEqual(ConversationScroll.place(content: .null, visible: visible), .atEnd)
        XCTAssertEqual(ConversationScroll.place(content: tall, visible: .null), .atEnd)
    }

    // MARK: - The pin on this phone's own send

    func testAnAppendBelowTheCapPins() {
        XCTAssertTrue(ConversationScroll.pinsOnSend(oldLastId: "a", newLastId: "b", oldCount: 3, newCount: 4))
        XCTAssertTrue(ConversationScroll.pinsOnSend(oldLastId: nil, newLastId: "a", oldCount: 0, newCount: 1))
    }

    func testAnAppendAtTheCapPinsEvenThoughTheCountDoesNotGrow() {
        XCTAssertTrue(ConversationScroll.pinsOnSend(oldLastId: "t20", newLastId: "t21", oldCount: 20, newCount: 20))
    }

    func testRemovingTheLastMessageNeverPins() {
        XCTAssertFalse(ConversationScroll.pinsOnSend(oldLastId: "c", newLastId: "b", oldCount: 3, newCount: 2))
        XCTAssertFalse(ConversationScroll.pinsOnSend(oldLastId: "a", newLastId: nil, oldCount: 1, newCount: 0))
    }

    func testTheSameLastIdNeverPins() {
        XCTAssertFalse(ConversationScroll.pinsOnSend(oldLastId: "a", newLastId: "a", oldCount: 3, newCount: 3))
        XCTAssertFalse(ConversationScroll.pinsOnSend(oldLastId: nil, newLastId: nil, oldCount: 0, newCount: 0))
    }

    func testFollowingIsEverywhereButAbove() {
        XCTAssertTrue(ConversationScroll.follows(.atEnd))
        XCTAssertTrue(ConversationScroll.follows(.pastEnd))
        XCTAssertFalse(ConversationScroll.follows(.above))
    }

    // MARK: - The corrective-scroll bound

    func testCorrectionsAreAllowedUpToTheBoundThenRefused() {
        var done = 0
        for n in 1...ConversationScroll.maxCorrections {
            let step = ConversationScroll.correction(for: .pastEnd, done: done)
            XCTAssertTrue(step.scroll, "correction \(n)")
            done = step.done
        }
        let refused = ConversationScroll.correction(for: .pastEnd, done: done)
        XCTAssertFalse(refused.scroll)
        XCTAssertEqual(refused.done, done)
        XCTAssertFalse(ConversationScroll.correction(for: .pastEnd, done: refused.done).scroll)
    }

    func testAtEndResetsTheCountAndAllowsAgain() {
        var done = ConversationScroll.maxCorrections
        let reset = ConversationScroll.correction(for: .atEnd, done: done)
        XCTAssertFalse(reset.scroll)
        XCTAssertEqual(reset.done, 0)
        done = reset.done
        XCTAssertTrue(ConversationScroll.correction(for: .pastEnd, done: done).scroll)
    }

    func testAboveResetsTheCountAndNeverScrolls() {
        let step = ConversationScroll.correction(for: .above, done: 2)
        XCTAssertFalse(step.scroll)
        XCTAssertEqual(step.done, 0)
    }
}
