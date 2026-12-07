// NostromoKit — ApprovalRowStatusTextTests.swift
//
// AP2b: what a tool call's transcript row says about its permission request. The daemon's
// `approval_resolved.outcome` maps to one status, each status to one exact line (or to nothing).

import XCTest
@testable import NostromoKit

final class ApprovalRowStatusTextTests: XCTestCase {

    private let utc = TimeZone(identifier: "UTC")!
    private let enUS = Locale(identifier: "en_US")

    // MARK: - outcome -> status

    func testAnAllowedOnceOutcomeReadsAsApprovedAtThatTime() {
        XCTAssertEqual(ApprovalRowStatus.forOutcome("allowed_once", atMs: 1_234), .approved(atMs: 1_234))
    }

    func testAnAllowedForSessionOutcomeReadsAsApprovedAtThatTime() {
        XCTAssertEqual(ApprovalRowStatus.forOutcome("allowed_for_session", atMs: 5), .approved(atMs: 5))
    }

    func testAnAnsweredOutcomeReadsAsApprovedAtThatTime() {
        XCTAssertEqual(ApprovalRowStatus.forOutcome("answered", atMs: 99), .approved(atMs: 99))
    }

    func testDeniedAndDeniedAndStoppedBothReadAsDeniedByYou() {
        XCTAssertEqual(ApprovalRowStatus.forOutcome("denied", atMs: 1), .deniedByYou)
        XCTAssertEqual(ApprovalRowStatus.forOutcome("denied_and_stopped", atMs: 1), .deniedByYou)
    }

    func testATimedOutOutcomeReadsAsDeniedForNoAnswer() {
        XCTAssertEqual(ApprovalRowStatus.forOutcome("timed_out", atMs: 1), .deniedNoAnswer)
    }

    func testANoAppOutcomeReadsAsDeniedBecauseNostromoClosed() {
        XCTAssertEqual(ApprovalRowStatus.forOutcome("no_app", atMs: 1), .deniedAppClosed)
    }

    func testBothRestartOutcomesReadAsDeniedBecauseNostromoRestarted() {
        XCTAssertEqual(ApprovalRowStatus.forOutcome("restart", atMs: 1), .deniedRestarted)
        XCTAssertEqual(ApprovalRowStatus.forOutcome("restart_crash", atMs: 1), .deniedRestarted)
    }

    func testAnApprovalUnavailableOutcomeReadsAsDeniedUnavailable() {
        XCTAssertEqual(ApprovalRowStatus.forOutcome("approval_unavailable", atMs: 1), .deniedUnavailable)
    }

    func testAnInvalidRequestOutcomeReadsAsDeniedUnreadable() {
        XCTAssertEqual(ApprovalRowStatus.forOutcome("invalid_request", atMs: 1), .deniedUnreadable)
    }

    func testAGuardBlockedOutcomeReadsAsBlockedByTheGuard() {
        XCTAssertEqual(ApprovalRowStatus.forOutcome("guard_blocked", atMs: 1), .blockedByGuard)
    }

    func testRuleAllowedOutcomesReadAsTheirOwnStatuses() {
        XCTAssertEqual(ApprovalRowStatus.forOutcome("allowed_by_session_rule", atMs: 1), .allowedBySessionRule)
        XCTAssertEqual(ApprovalRowStatus.forOutcome("allowed_by_your_rule", atMs: 1), .allowedByYourRule)
    }

    func testAnAlwaysAllowOutcomeReadsAsApprovedByYouAndAYourRuleOutcomeAsYourRule() {
        XCTAssertEqual(ApprovalRowStatus.forOutcome("allowed_always", atMs: 42), .approved(atMs: 42))
        XCTAssertEqual(ApprovalRowStatus.forOutcome("allowed_by_your_rule", atMs: 42).text(timeZone: utc), "allowed by your rule")
        XCTAssertFalse(ApprovalRowStatus.forOutcome("allowed_always", atMs: 42).isRefusal)
    }

    func testWithdrawnAndCancelledOutcomesLeaveTheRowSayingNothing() {
        XCTAssertEqual(ApprovalRowStatus.forOutcome("withdrawn", atMs: 1), .withdrawn)
        XCTAssertEqual(ApprovalRowStatus.forOutcome("cancelled", atMs: 1), .withdrawn)
    }

    func testAnOutcomeThisBuildHasNoWordsForLeavesTheRowSayingNothing() {
        for outcome in ["deny_write_failed", "too_large", "something_new", "", "ALLOWED_ONCE", "allowed_once "] {
            XCTAssertEqual(ApprovalRowStatus.forOutcome(outcome, atMs: 1), .withdrawn, "outcome '\(outcome)'")
        }
    }

    // MARK: - status -> text

    func testAwaitingReadsAwaitingYourApproval() {
        XCTAssertEqual(ApprovalRowStatus.awaiting.text(timeZone: utc), "awaiting your approval")
    }

    func testRuleAllowedStatusesReadTheirRule() {
        XCTAssertEqual(ApprovalRowStatus.allowedBySessionRule.text(timeZone: utc), "allowed by session rule")
        XCTAssertEqual(ApprovalRowStatus.allowedByYourRule.text(timeZone: utc), "allowed by your rule")
    }

    func testEveryDenialReadsItsReason() {
        XCTAssertEqual(ApprovalRowStatus.deniedByYou.text(timeZone: utc), "denied by you")
        XCTAssertEqual(ApprovalRowStatus.deniedNoAnswer.text(timeZone: utc), "denied: no answer in 15 min")
        XCTAssertEqual(ApprovalRowStatus.deniedAppClosed.text(timeZone: utc), "denied: Nostromo closed")
        XCTAssertEqual(ApprovalRowStatus.deniedRestarted.text(timeZone: utc), "denied: Nostromo restarted")
        XCTAssertEqual(ApprovalRowStatus.deniedUnavailable.text(timeZone: utc), "denied: approvals unavailable")
        XCTAssertEqual(ApprovalRowStatus.deniedUnreadable.text(timeZone: utc), "denied: unreadable request")
    }

    func testABlockedCallReadsTheGuardByName() {
        XCTAssertEqual(ApprovalRowStatus.blockedByGuard.text(timeZone: utc), "blocked: production-shell guard")
    }

    func testAWithdrawnRequestSaysNothing() {
        XCTAssertNil(ApprovalRowStatus.withdrawn.text(timeZone: utc))
    }

    // MARK: - approved by you · HH:mm

    /// 2025-10-09 14:02:30 UTC.
    private let afternoonMs: UInt64 = 1_760_018_550_000

    func testApprovedReadsTheTimeOnA24HourClockInTheGivenZone() {
        XCTAssertEqual(ApprovalRowStatus.approved(atMs: afternoonMs).text(timeZone: utc),
                       "approved by you \u{00B7} 14:02")
    }

    func testTheSameMomentReadsDifferentlyInAnotherZone() {
        let tokyo = TimeZone(identifier: "Asia/Tokyo")!        // UTC+9, 23:02
        let chicago = TimeZone(identifier: "America/Chicago")! // UTC-5 in October (CDT), 09:02
        XCTAssertEqual(ApprovalRowStatus.approved(atMs: afternoonMs).text(timeZone: tokyo),
                       "approved by you \u{00B7} 23:02")
        XCTAssertEqual(ApprovalRowStatus.approved(atMs: afternoonMs).text(timeZone: chicago),
                       "approved by you \u{00B7} 09:02")
    }

    func testHoursAndMinutesBelowTenKeepTheirLeadingZero() {
        // 2025-10-09 03:05:00 UTC
        let ms: UInt64 = 1_759_979_100_000
        XCTAssertEqual(ApprovalRowStatus.approved(atMs: ms).text(timeZone: utc), "approved by you \u{00B7} 03:05")
    }

    func testMidnightReadsZeroZeroZeroZeroNotTwelveOrTwentyFour() {
        // 2025-10-09 00:00:00 UTC
        let ms: UInt64 = 1_759_968_000_000
        XCTAssertEqual(ApprovalRowStatus.approved(atMs: ms).text(timeZone: utc), "approved by you \u{00B7} 00:00")
    }

    func testTheLastMinuteOfTheDayReadsTwentyThreeFiftyNine() {
        // 2025-10-09 23:59:59 UTC
        let ms: UInt64 = 1_760_054_399_000
        XCTAssertEqual(ApprovalRowStatus.approved(atMs: ms).text(timeZone: utc), "approved by you \u{00B7} 23:59")
    }

    func testAfternoonReadsOnA24HourClockNotWithAnAmPmSuffix() {
        let text = ApprovalRowStatus.approved(atMs: afternoonMs).text(timeZone: utc) ?? ""
        XCTAssertFalse(text.localizedCaseInsensitiveContains("pm"))
        XCTAssertFalse(text.localizedCaseInsensitiveContains("am"))
    }

    // MARK: - isAwaiting

    func testOnlyAwaitingIsAwaiting() {
        XCTAssertTrue(ApprovalRowStatus.awaiting.isAwaiting)
        let others: [ApprovalRowStatus] = [
            .approved(atMs: 1), .allowedBySessionRule, .allowedByYourRule, .deniedByYou, .deniedNoAnswer,
            .deniedAppClosed, .deniedRestarted, .deniedUnavailable, .deniedUnreadable, .blockedByGuard, .withdrawn,
        ]
        for status in others { XCTAssertFalse(status.isAwaiting, "\(status)") }
    }

    // MARK: - nothing but words

    func testEveryStatusExceptWithdrawnHasANonEmptyLine() {
        let all: [ApprovalRowStatus] = [
            .awaiting, .approved(atMs: 1), .allowedBySessionRule, .allowedByYourRule, .deniedByYou,
            .deniedNoAnswer, .deniedAppClosed, .deniedRestarted, .deniedUnavailable, .deniedUnreadable,
            .blockedByGuard,
        ]
        for status in all {
            let text = status.text(timeZone: utc)
            XCTAssertNotNil(text, "\(status)")
            XCTAssertFalse((text ?? "").isEmpty, "\(status)")
        }
    }

    // MARK: - Answered from a device

    /// A narrow no-break space before am/pm reads as a plain space.
    private func plain(_ text: String?) -> String? {
        text?.replacingOccurrences(of: "\u{202F}", with: " ").replacingOccurrences(of: "\u{00A0}", with: " ")
    }

    /// 2024-12-05 14:47:00 UTC.
    private let afternoon: UInt64 = 1_733_410_020_000

    func testAnAllowOnceFromADeviceReadsAsApprovedFromThatDevice() {
        XCTAssertEqual(ApprovalRowStatus.forOutcome("allowed_once", atMs: afternoon, device: "Ada's iPhone"),
                       .approvedFromDevice(device: "Ada's iPhone", atMs: afternoon))
    }

    func testADenyFromADeviceReadsAsDeniedFromThatDevice() {
        XCTAssertEqual(ApprovalRowStatus.forOutcome("denied", atMs: afternoon, device: "Ada's iPhone"),
                       .deniedFromDevice(device: "Ada's iPhone", atMs: afternoon))
    }

    func testAnyOtherOutcomeDropsTheDevicesName() {
        let outcomes = ["allowed_for_session", "allowed_always", "answered", "denied_and_stopped", "timed_out",
                        "allowed_by_session_rule", "allowed_by_your_rule", "withdrawn", "something_new"]
        for outcome in outcomes {
            XCTAssertEqual(ApprovalRowStatus.forOutcome(outcome, atMs: 7, device: "Ada's iPhone"),
                           ApprovalRowStatus.forOutcome(outcome, atMs: 7), outcome)
        }
        XCTAssertEqual(ApprovalRowStatus.forOutcome("allowed_for_session", atMs: 7, device: "Ada's iPhone"), .approved(atMs: 7))
    }

    func testWithNoDeviceAnAllowOnceAndADenyReadAsBefore() {
        XCTAssertEqual(ApprovalRowStatus.forOutcome("allowed_once", atMs: 9, device: nil), .approved(atMs: 9))
        XCTAssertEqual(ApprovalRowStatus.forOutcome("denied", atMs: 9, device: nil), .deniedByYou)
        XCTAssertEqual(ApprovalRowStatus.forOutcome("allowed_once", atMs: 9), .approved(atMs: 9))
    }

    func testTheRowSaysWhichDeviceAllowedItAndWhenOnATwelveHourClock() {
        XCTAssertEqual(plain(ApprovalRowStatus.approvedFromDevice(device: "Ada's iPhone", atMs: afternoon).text(timeZone: utc, locale: enUS)),
                       "Allowed from Ada's iPhone \u{00B7} 2:47 pm")
    }

    func testTheRowSaysWhichDeviceDeniedItAndWhen() {
        XCTAssertEqual(plain(ApprovalRowStatus.deniedFromDevice(device: "Ada's iPhone", atMs: afternoon).text(timeZone: utc, locale: enUS)),
                       "Denied from Ada's iPhone \u{00B7} 2:47 pm")
    }

    func testTheDeviceClockUsesLowercaseAmPmAndNoLeadingZeroOnTheHour() {
        let cases: [(ms: UInt64, text: String)] = [
            (1_733_389_500_000, "9:05 am"),    // 09:05 UTC
            (1_733_400_000_000, "12:00 pm"),   // noon
            (1_733_356_800_000, "12:00 am"),   // midnight
            (1_733_358_600_000, "12:30 am"),   // half past midnight
            (1_733_443_140_000, "11:59 pm"),   // 23:59 UTC
        ]
        for (ms, time) in cases {
            XCTAssertEqual(plain(ApprovalRowStatus.approvedFromDevice(device: "Ada's iPhone", atMs: ms).text(timeZone: utc, locale: enUS)),
                           "Allowed from Ada's iPhone \u{00B7} \(time)", time)
        }
    }

    func testTheDeviceClockFollowsTheZoneItIsGiven() {
        let chicago = TimeZone(identifier: "America/Chicago")!   // CST in December: 8:47 am
        XCTAssertEqual(plain(ApprovalRowStatus.approvedFromDevice(device: "Ada's iPhone", atMs: afternoon).text(timeZone: chicago, locale: enUS)),
                       "Allowed from Ada's iPhone \u{00B7} 8:47 am")
    }

    func testADeviceAnswerNeverReadsAsApprovedOrDeniedByYou() {
        let allowed = ApprovalRowStatus.approvedFromDevice(device: "Ada's iPhone", atMs: afternoon).text(timeZone: utc) ?? ""
        let denied = ApprovalRowStatus.deniedFromDevice(device: "Ada's iPhone", atMs: afternoon).text(timeZone: utc) ?? ""
        XCTAssertFalse(allowed.contains("by you"), allowed)
        XCTAssertFalse(denied.contains("by you"), denied)
    }

    func testOnlyADeviceDenyIsARefusal() {
        XCTAssertTrue(ApprovalRowStatus.deniedFromDevice(device: "Ada's iPhone", atMs: 1).isRefusal)
        XCTAssertFalse(ApprovalRowStatus.approvedFromDevice(device: "Ada's iPhone", atMs: 1).isRefusal)
    }

    func testADeviceAnswerIsNotAwaiting() {
        XCTAssertFalse(ApprovalRowStatus.approvedFromDevice(device: "Ada's iPhone", atMs: 1).isAwaiting)
        XCTAssertFalse(ApprovalRowStatus.deniedFromDevice(device: "Ada's iPhone", atMs: 1).isAwaiting)
    }
}

// MARK: - One time format with the card

/// The Mac's approval card and the tool row say the same time for a device's answer, through one formatter
/// (`ApprovalDeviceClock`), in the locale and zone they are given.
final class ApprovalDeviceTimeFormatTests: XCTestCase {

    private let utc = TimeZone(identifier: "UTC")!
    /// 2024-12-05 14:47:00 UTC.
    private let atMs: UInt64 = 1_733_410_020_000

    private func plain(_ text: String?) -> String {
        (text ?? "").replacingOccurrences(of: "\u{202F}", with: " ").replacingOccurrences(of: "\u{00A0}", with: " ")
    }

    func testA24HourLocaleReadsTheRowTimeWithoutAmPm() {
        for id in ["de_DE", "en_GB"] {
            let locale = Locale(identifier: id)
            let allowed = plain(ApprovalRowStatus.approvedFromDevice(device: "Ada's iPhone", atMs: atMs).text(timeZone: utc, locale: locale))
            let denied = plain(ApprovalRowStatus.deniedFromDevice(device: "Ada's iPhone", atMs: atMs).text(timeZone: utc, locale: locale))
            XCTAssertEqual(allowed, "Allowed from Ada's iPhone \u{00B7} 14:47", id)
            XCTAssertEqual(denied, "Denied from Ada's iPhone \u{00B7} 14:47", id)
        }
    }

    func testATwelveHourLocaleReadsTheRowTimeWithLowercaseAmPm() {
        let locale = Locale(identifier: "en_US")
        XCTAssertEqual(plain(ApprovalRowStatus.approvedFromDevice(device: "Ada's iPhone", atMs: atMs).text(timeZone: utc, locale: locale)),
                       "Allowed from Ada's iPhone \u{00B7} 2:47 pm")
        XCTAssertEqual(plain(ApprovalRowStatus.deniedFromDevice(device: "Ada's iPhone", atMs: atMs).text(timeZone: utc, locale: locale)),
                       "Denied from Ada's iPhone \u{00B7} 2:47 pm")
    }

    func testTheRowTimeIsTheSharedDeviceClockInAnyLocaleAndZone() {
        let tokyo = TimeZone(identifier: "Asia/Tokyo")!
        for id in ["en_US", "en_GB", "de_DE", "fr_FR", "en_US_POSIX"] {
            for zone in [utc, tokyo] {
                let locale = Locale(identifier: id)
                let clock = plain(ApprovalDeviceClock.string(atMs: atMs, timeZone: zone, locale: locale))
                XCTAssertEqual(plain(ApprovalRowStatus.approvedFromDevice(device: "D", atMs: atMs).text(timeZone: zone, locale: locale)),
                               "Allowed from D \u{00B7} \(clock)", "\(id) \(zone.identifier)")
            }
        }
    }

    func testTheSharedDeviceClockIgnoresTheMachineZoneAndLocale() {
        // 14:47 UTC is 23:47 in Tokyo; asked in de_DE it reads the same wherever the tests run.
        XCTAssertEqual(plain(ApprovalDeviceClock.string(atMs: atMs, timeZone: TimeZone(identifier: "Asia/Tokyo")!,
                                                        locale: Locale(identifier: "de_DE"))), "23:47")
        XCTAssertEqual(plain(ApprovalDeviceClock.string(atMs: atMs, timeZone: utc, locale: Locale(identifier: "en_US"))), "2:47 pm")
    }

    func testTheRowOfAnAnswerYouGaveStaysOnTheTwentyFourHourClockInAnyLocale() {
        // Only a device's answer follows the locale; "approved by you" keeps its HH:mm.
        XCTAssertEqual(ApprovalRowStatus.approved(atMs: atMs).text(timeZone: utc, locale: Locale(identifier: "en_US")),
                       "approved by you \u{00B7} 14:47")
    }
}
