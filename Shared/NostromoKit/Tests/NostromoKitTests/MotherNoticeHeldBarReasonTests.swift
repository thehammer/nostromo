// NostromoKit — MotherNoticeHeldBarReasonTests.swift
//
// Which held bar a focus shows when the daemon reports several reasons at once, and the bar's words
// for a session that is not running.

import XCTest
@testable import NostromoKit

final class MotherNoticeHeldBarReasonTests: XCTestCase {

    private func focus(chainHeld: Bool = false, held: (String, Int)? = nil) throws -> MotherFocusNoticeState {
        var f: [String: Any] = ["tag": "ada-1", "mode": "wake", "chain_held": chainHeld]
        if let held { f["held"] = ["reason": held.0, "count": held.1] }
        let json: [String: Any] = ["enabled": true, "focuses": [f]]
        return try XCTUnwrap(MotherNoticeStateWire.decode(from: json)?.focus(tag: "ada-1"))
    }

    func testChainHeldOutranksCap() throws {
        XCTAssertEqual(try focus(chainHeld: true, held: ("cap", 2)).heldBarReason, .loopGuard)
    }

    func testChainHeldOutranksSessionNotRunning() throws {
        XCTAssertEqual(try focus(chainHeld: true, held: ("session_not_running", 2)).heldBarReason, .loopGuard)
    }

    func testCapIsNotMistakenForSessionNotRunning() throws {
        // A held entry carries one reason, so cap never co-occurs with session_not_running on the
        // wire; cap must still show as cap.
        XCTAssertEqual(try focus(held: ("cap", 2)).heldBarReason, .cap)
    }

    func testSessionNotRunningWithNoticesShowsTheCount() throws {
        XCTAssertEqual(try focus(held: ("session_not_running", 3)).heldBarReason, .sessionNotRunning(count: 3))
    }

    func testSessionNotRunningWithZeroNoticesShowsNoBar() throws {
        XCTAssertNil(try focus(held: ("session_not_running", 0)).heldBarReason)
    }

    func testAnUnknownHeldReasonShowsNoBar() throws {
        XCTAssertNil(try focus(held: ("something_new", 4)).heldBarReason)
    }

    func testSessionNotRunningTextPluralises() {
        XCTAssertEqual(MotherNoticeText.heldBarText(.sessionNotRunning(count: 3)),
                       "3 notices waiting \u{00B7} session not running")
    }

    func testSessionNotRunningTextSingular() {
        XCTAssertEqual(MotherNoticeText.heldBarText(.sessionNotRunning(count: 1)),
                       "1 notice waiting \u{00B7} session not running")
    }
}
