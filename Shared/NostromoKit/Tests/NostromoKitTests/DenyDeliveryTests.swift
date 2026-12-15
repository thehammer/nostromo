// NostromoKit — DenyDeliveryTests.swift
//
// When the Deny-only confirm may be put on screen: the same rules the approval route and decision sheet follow,
// plus a short life (30 s), the app being in front, and one Deny at a time.

import XCTest
@testable import NostromoKit

final class DenyDeliveryTests: XCTestCase {

    private let t0 = Date(timeIntervalSince1970: 1_000_000)

    private func decide(after seconds: TimeInterval = 1, active: Bool = true, prompt: Bool = false,
                        sheet: Bool = false) -> DenyDelivery {
        DenyDelivery.decide(since: t0, now: t0.addingTimeInterval(seconds), appActive: active,
                            criticalPromptActive: prompt, otherSheetUp: sheet)
    }

    func testItIsShownAtOnceWhenNothingElseIsUp() {
        XCTAssertEqual(decide(), .present)
    }

    func testItHoldsWhileAFaceIDOrGrantPromptIsUpAndIsNeverShownOverIt() {
        XCTAssertEqual(decide(prompt: true), .hold)
        XCTAssertEqual(decide(prompt: true, sheet: true), .hold)
    }

    func testItClosesTheOtherSheetsFirstSoTheDecisionSheetDoesNotKeepItOffScreen() {
        XCTAssertEqual(decide(sheet: true), .dismissSheetsFirst)
    }

    func testItWaitsForTheAppToBeInFront() {
        XCTAssertEqual(decide(active: false), .hold)
        XCTAssertEqual(decide(active: false, prompt: true), .hold)
    }

    func testARequestThatWaitedPastItsLifetimeIsDroppedNotShownOnALaterOpen() {
        XCTAssertEqual(DenyDelivery.lifetime, 30)
        XCTAssertEqual(decide(after: 30), .present, "at the limit")
        XCTAssertEqual(decide(after: 31), .expired)
        XCTAssertEqual(decide(after: 3_600, active: true), .expired, "the watch tap, shown the next morning")
        XCTAssertEqual(decide(after: 31, active: false), .expired, "still not in front: gone, not held for ever")
        XCTAssertEqual(decide(after: 31, prompt: true), .expired)
        XCTAssertEqual(decide(after: 31, sheet: true), .expired)
    }

    func testASecondDenyWhileOneIsHeldOrOnScreenIsIgnored() {
        XCTAssertTrue(DenyDelivery.accepts(held: false, onScreen: false))
        XCTAssertFalse(DenyDelivery.accepts(held: true, onScreen: false), "held for a prompt")
        XCTAssertFalse(DenyDelivery.accepts(held: false, onScreen: true), "on screen, possibly denying")
        XCTAssertFalse(DenyDelivery.accepts(held: true, onScreen: true))
    }
}
