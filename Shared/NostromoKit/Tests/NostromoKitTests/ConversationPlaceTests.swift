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

    func testContentShorterThanTheViewportIsAtEnd() {
        XCTAssertEqual(ConversationScroll.place(content: content(height: 200, bottomBelow: -300), visible: visible), .atEnd)
        XCTAssertEqual(ConversationScroll.place(content: content(height: 600, bottomBelow: -500), visible: visible), .atEnd)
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
