// NostromoKit — ReconnectGraceTests.swift
//
// What a reconnect the app started itself may show. A failure of the attempt after a deliberate
// drop, inside the window, is not yet "cannot reach Nostromo"; nothing else is held back, and the
// only route to "no longer paired" is never delayed (PRD-AC22). Time is injected: no clock is read.

import XCTest
@testable import NostromoKit

final class ReconnectGraceTests: XCTestCase {

    private let t0 = Date(timeIntervalSinceReferenceDate: 800_000_000)
    private func at(_ seconds: TimeInterval) -> Date { t0.addingTimeInterval(seconds) }
    private var window: TimeInterval { ReconnectGrace.window }

    func testADeliberateDropOpensAWindow() {
        var grace = ReconnectGrace()
        XCTAssertFalse(grace.isQuiet)
        grace.deliberateDrop(at: t0)
        XCTAssertTrue(grace.isQuiet)
    }

    func testAnUnreachableFailureJustInsideTheWindowStaysConnecting() {
        var grace = ReconnectGrace()
        grace.deliberateDrop(at: t0)
        XCTAssertEqual(grace.attemptFailed(state: .unreachable, at: at(window - 0.001)), .stayConnecting)
    }

    func testAnUnreachableFailureAtTheEndOfTheWindowIsPublished() {
        var grace = ReconnectGrace()
        grace.deliberateDrop(at: t0)
        XCTAssertEqual(grace.attemptFailed(state: .unreachable, at: at(window)), .publish(.unreachable))
        XCTAssertFalse(grace.isQuiet, "publishing the failure ends the quiet period")
    }

    func testAnUnreachableFailureWellAfterTheWindowIsPublished() {
        var grace = ReconnectGrace()
        grace.deliberateDrop(at: t0)
        XCTAssertEqual(grace.attemptFailed(state: .unreachable, at: at(window + 60)), .publish(.unreachable))
    }

    func testRepeatedFailuresInsideTheWindowAllStayConnecting() {
        var grace = ReconnectGrace()
        grace.deliberateDrop(at: t0)
        XCTAssertEqual(grace.attemptFailed(state: .unreachable, at: at(1)), .stayConnecting)
        XCTAssertEqual(grace.attemptFailed(state: .unreachable, at: at(2)), .stayConnecting)
        XCTAssertTrue(grace.isQuiet)
    }

    func testNotPairedInsideTheWindowIsPublishedAtOnceAndClosesIt() {
        var grace = ReconnectGrace()
        grace.deliberateDrop(at: t0)
        XCTAssertEqual(grace.attemptFailed(state: .notPaired(reason: "revoked"), at: at(1)),
                       .publish(.notPaired(reason: "revoked")))
        XCTAssertFalse(grace.isQuiet)
        XCTAssertEqual(grace.attemptFailed(state: .unreachable, at: at(2)), .publish(.unreachable),
                       "the window stays closed")
    }

    func testLocalNetworkDeniedInsideTheWindowIsPublishedAtOnceAndClosesIt() {
        var grace = ReconnectGrace()
        grace.deliberateDrop(at: t0)
        XCTAssertEqual(grace.attemptFailed(state: .localNetworkDenied, at: at(1)), .publish(.localNetworkDenied))
        XCTAssertFalse(grace.isQuiet)
        XCTAssertEqual(grace.attemptFailed(state: .unreachable, at: at(2)), .publish(.unreachable))
    }

    func testAUserRetryClosesTheWindowAndTheNextUnreachableFailureIsPublished() {
        var grace = ReconnectGrace()
        grace.deliberateDrop(at: t0)
        grace.userRetry(at: at(1))
        XCTAssertFalse(grace.isQuiet)
        XCTAssertEqual(grace.attemptFailed(state: .unreachable, at: at(2)), .publish(.unreachable))
    }

    func testASecondDeliberateDropRestartsTheWindow() {
        var grace = ReconnectGrace()
        grace.deliberateDrop(at: t0)
        grace.deliberateDrop(at: at(window - 1))
        // Past the first window's end, inside the second's.
        XCTAssertEqual(grace.attemptFailed(state: .unreachable, at: at(window + 1)), .stayConnecting)
        // Past the second window's end.
        XCTAssertEqual(grace.attemptFailed(state: .unreachable, at: at(2 * window)), .publish(.unreachable))
    }

    func testConnectingClosesTheWindowSoALaterUnreachableIsPublished() {
        var grace = ReconnectGrace()
        grace.deliberateDrop(at: t0)
        grace.connected()
        XCTAssertFalse(grace.isQuiet)
        XCTAssertEqual(grace.attemptFailed(state: .unreachable, at: at(1)), .publish(.unreachable))
    }

    func testWithoutAWindowAnUnreachableFailureIsPublished() {
        var grace = ReconnectGrace()
        XCTAssertEqual(grace.attemptFailed(state: .unreachable, at: t0), .publish(.unreachable))
        XCTAssertFalse(grace.isQuiet)
    }

    func testWithoutAWindowEveryOtherFailureIsPublishedAsClassified() {
        var grace = ReconnectGrace()
        XCTAssertEqual(grace.attemptFailed(state: .notPaired(reason: "x"), at: t0), .publish(.notPaired(reason: "x")))
        XCTAssertEqual(grace.attemptFailed(state: .localNetworkDenied, at: t0), .publish(.localNetworkDenied))
    }

    // MARK: - TLS (T3): answers about the key and plaintext are never held back

    func testAChangedServerKeyInsideTheWindowIsPublishedAtOnce() {
        var grace = ReconnectGrace()
        grace.deliberateDrop(at: t0)
        XCTAssertEqual(grace.attemptFailed(state: .serverKeyChanged(seen: "FC53 BDFA DBC7 6737"), at: at(1)),
                       .publish(.serverKeyChanged(seen: "FC53 BDFA DBC7 6737")))
    }

    func testSecureConnectionNeededInsideTheWindowIsPublishedAtOnce() {
        var grace = ReconnectGrace()
        grace.deliberateDrop(at: t0)
        XCTAssertEqual(grace.attemptFailed(state: .secureConnectionNeeded, at: at(1)), .publish(.secureConnectionNeeded))
    }

    func testUnreachableIsStillHeldInsideTheWindow() {
        var grace = ReconnectGrace()
        grace.deliberateDrop(at: t0)
        XCTAssertEqual(grace.attemptFailed(state: .unreachable, at: at(1)), .stayConnecting)
    }

    func testWithoutAWindowTheTLSStatesArePublishedAsClassified() {
        var grace = ReconnectGrace()
        XCTAssertEqual(grace.attemptFailed(state: .serverKeyChanged(seen: ""), at: t0), .publish(.serverKeyChanged(seen: "")))
        XCTAssertEqual(grace.attemptFailed(state: .secureConnectionNeeded, at: t0), .publish(.secureConnectionNeeded))
    }
}
