// NostromoKit — AppearScrollTests.swift
//
// The end-scroll when the paired machine's conversation appears (and its second pass): only for a reader
// who was following, never over a saved place that is waiting to be restored or has just been, never
// under a finger. Every combination.

import XCTest
@testable import NostromoKit

final class AppearScrollTests: XCTestCase {

    func testEveryCombination() {
        for restore in [false, true] {
            for following in [false, true] {
                for finger in [false, true] {
                    let expected = following && !restore && !finger
                    XCTAssertEqual(
                        AppearScroll.scrollsToEnd(restorePendingOrJustRan: restore, wasFollowing: following,
                                                  fingerDown: finger),
                        expected, "restore: \(restore), following: \(following), finger: \(finger)")
                }
            }
        }
    }

    func testAFollowerWithNoSavedPlaceAndNoFingerScrollsToTheEnd() {
        XCTAssertTrue(AppearScroll.scrollsToEnd(restorePendingOrJustRan: false, wasFollowing: true, fingerDown: false))
    }

    func testASavedPlaceIsNeverPulledToTheEndEvenForAFollower() {
        XCTAssertFalse(AppearScroll.scrollsToEnd(restorePendingOrJustRan: true, wasFollowing: true, fingerDown: false))
    }

    func testAReaderWhoScrolledUpIsNeverPulledDown() {
        XCTAssertFalse(AppearScroll.scrollsToEnd(restorePendingOrJustRan: false, wasFollowing: false, fingerDown: false))
    }
}
