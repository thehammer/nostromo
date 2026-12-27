// NostromoKit — WatchNotificationResponderTests.swift
//
// A mirrored Allow/Deny notification on the watch never decides anything there: the answer needs the
// phone's Face ID, so the watch only sends the person to the iPhone. The responder has no transport and
// builds nothing; these pin what it says for each button.

import XCTest
@testable import NostromoKit

final class WatchNotificationResponderTests: XCTestCase {

    func testAnswerAndDenySendThePersonToTheIPhoneForThatHost() {
        for identifier in [NotificationActions.answerIdentifier, NotificationActions.denyIdentifier] {
            XCTAssertEqual(WatchNotificationResponder.outcome(actionIdentifier: identifier,
                                                              userInfo: ["host": "kobe"]),
                           .openOnIPhone(host: "kobe"), identifier)
        }
    }

    func testAMissingOrEmptyHostIsNilNotAnEmptyString() {
        for identifier in [NotificationActions.answerIdentifier, NotificationActions.denyIdentifier] {
            XCTAssertEqual(WatchNotificationResponder.outcome(actionIdentifier: identifier, userInfo: [:]),
                           .openOnIPhone(host: nil))
            XCTAssertEqual(WatchNotificationResponder.outcome(actionIdentifier: identifier, userInfo: ["host": ""]),
                           .openOnIPhone(host: nil))
            XCTAssertEqual(WatchNotificationResponder.outcome(actionIdentifier: identifier, userInfo: ["host": 7]),
                           .openOnIPhone(host: nil))
        }
    }

    func testATapOnTheNotificationOpensTheApp() {
        XCTAssertEqual(WatchNotificationResponder.outcome(
            actionIdentifier: "com.apple.UNNotificationDefaultActionIdentifier", userInfo: ["host": "kobe"]),
                       .openApp)
    }

    func testDismissingOrAnUnknownActionDoesNothing() {
        for identifier in ["com.apple.UNNotificationDismissActionIdentifier", "some.future.action", ""] {
            XCTAssertEqual(WatchNotificationResponder.outcome(actionIdentifier: identifier,
                                                              userInfo: ["host": "kobe"]), .ignore, identifier)
        }
    }
}
