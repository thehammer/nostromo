// NostromoKit — ConnectionNoticeTests.swift
//
// What the connection line at the top of the phone says. Decided from plain values with a fixed
// locale, calendar and clock, so the text does not depend on the machine running the test.

import XCTest
@testable import NostromoKit

final class ConnectionNoticeTests: XCTestCase {

    private let locale = Locale(identifier: "en_US")
    private let calendar: Calendar = {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(identifier: "America/Chicago")!
        return calendar
    }()

    private func date(_ month: Int, _ day: Int, _ hour: Int, _ minute: Int) -> Date {
        calendar.date(from: DateComponents(year: 2026, month: month, day: day, hour: hour, minute: minute))!
    }

    private var now: Date { date(12, 7, 15, 0) }
    private var earlierToday: Date { date(12, 7, 14, 41) }
    private var yesterday: Date { date(12, 6, 14, 41) }

    /// Newer systems put U+202F (or U+00A0) before AM/PM; compare with plain spaces.
    private func plain(_ text: String) -> String {
        text.replacingOccurrences(of: "\u{202F}", with: " ").replacingOccurrences(of: "\u{00A0}", with: " ")
    }

    private func line(_ state: ConnectionState, quiet: Bool = false, isStale: Bool = true,
                      lastKnownAt: Date?, banner: String = "Can't reach Nostromo") -> ConnectionNotice {
        ConnectionNotice.line(state: state, quiet: quiet, isStale: isStale, lastKnownAt: lastKnownAt,
                              now: now, calendar: calendar, locale: locale, unreachableBanner: banner)
    }

    private func connectingText(_ notice: ConnectionNotice) -> String? {
        if case .connecting(let text) = notice { return plain(text) }
        return nil
    }

    private func unreachable(_ notice: ConnectionNotice) -> (banner: String, age: String?)? {
        if case .unreachable(let banner, let age) = notice { return (banner, age.map(plain)) }
        return nil
    }

    func testConnectingOverContentFromEarlierTodayShowsOnlyTheTime() {
        XCTAssertEqual(connectingText(line(.connecting, lastKnownAt: earlierToday)),
                       "Connecting… showing 2:41 PM")
    }

    func testConnectingOverContentFromYesterdayShowsTheDateAndTime() throws {
        let text = try XCTUnwrap(connectingText(line(.connecting, lastKnownAt: yesterday)))
        XCTAssertTrue(text.hasPrefix("Connecting… showing "))
        XCTAssertTrue(text.contains("Dec"), text)
        XCTAssertTrue(text.contains("6"), text)
        XCTAssertTrue(text.hasSuffix("2:41 PM"), text)
    }

    func testConnectingOverStaleContentWithNoKnownTimeSaysJustConnecting() {
        XCTAssertEqual(connectingText(line(.connecting, lastKnownAt: nil)), "Connecting…")
    }

    func testConnectingOverContentThatIsNotStaleSaysNothing() {
        XCTAssertEqual(line(.connecting, isStale: false, lastKnownAt: earlierToday), .none)
    }

    func testAQuietReconnectSaysNothingInAnyState() {
        for state: ConnectionState in [.connecting, .unreachable, .localNetworkDenied, .connected] {
            XCTAssertEqual(line(state, quiet: true, lastKnownAt: earlierToday), .none, "\(state)")
        }
    }

    func testConnectedAndNotPairedSayNothing() {
        XCTAssertEqual(line(.connected, isStale: false, lastKnownAt: nil), .none)
        XCTAssertEqual(line(.connected, lastKnownAt: earlierToday), .none)
        XCTAssertEqual(line(.notPaired(reason: "revoked"), lastKnownAt: earlierToday), .none)
    }

    func testUnreachableWithStaleContentCarriesTheBannerAndTheAge() throws {
        let result = try XCTUnwrap(unreachable(line(.unreachable, lastKnownAt: earlierToday, banner: "No route")))
        XCTAssertEqual(result.banner, "No route")
        XCTAssertEqual(result.age, "Showing 2:41 PM")
    }

    func testUnreachableWithContentFromYesterdayCarriesTheDateInTheAge() throws {
        let result = try XCTUnwrap(unreachable(line(.unreachable, lastKnownAt: yesterday)))
        let age = try XCTUnwrap(result.age)
        XCTAssertTrue(age.hasPrefix("Showing "), age)
        XCTAssertTrue(age.contains("Dec"), age)
    }

    func testUnreachableWithoutStaleContentHasNoAge() throws {
        let result = try XCTUnwrap(unreachable(line(.unreachable, isStale: false, lastKnownAt: earlierToday)))
        XCTAssertEqual(result.banner, "Can't reach Nostromo")
        XCTAssertNil(result.age)
    }

    func testUnreachableWithStaleContentButNoKnownTimeHasNoAge() throws {
        let result = try XCTUnwrap(unreachable(line(.unreachable, lastKnownAt: nil)))
        XCTAssertNil(result.age)
    }

    func testLocalNetworkDeniedIsItsOwnNotice() {
        XCTAssertEqual(line(.localNetworkDenied, lastKnownAt: earlierToday), .localNetworkDenied)
        XCTAssertEqual(line(.localNetworkDenied, isStale: false, lastKnownAt: nil), .localNetworkDenied)
    }

    func testTheRetryButtonSaysTryNow() {
        XCTAssertEqual(ConnectionNotice.tryNow, "Try now")
    }

    // MARK: - TLS (T3)

    func testSecureConnectionNeededIsItsOwnNotice() {
        XCTAssertEqual(line(.secureConnectionNeeded, lastKnownAt: earlierToday), .secureConnectionNeeded)
        XCTAssertEqual(line(.secureConnectionNeeded, isStale: false, lastKnownAt: nil), .secureConnectionNeeded)
    }

    func testAChangedServerKeyIsItsOwnNoticeCarryingWhatWasSeen() {
        XCTAssertEqual(line(.serverKeyChanged(seen: "7B10 E5D2 4F2A 91C3"), lastKnownAt: earlierToday),
                       .serverKeyChanged(seen: "7B10 E5D2 4F2A 91C3"))
        XCTAssertEqual(line(.serverKeyChanged(seen: ""), isStale: false, lastKnownAt: nil), .serverKeyChanged(seen: ""))
    }

    func testTheTLSNoticesAreNeverTheUnreachableBanner() {
        for state: ConnectionState in [.secureConnectionNeeded, .serverKeyChanged(seen: "AB")] {
            XCTAssertNil(unreachable(line(state, lastKnownAt: earlierToday)), "\(state) is not can't-reach")
        }
    }
}
