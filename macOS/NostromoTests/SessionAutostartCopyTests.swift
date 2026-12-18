import XCTest
import NostromoKit

// Every word the app says about the daemon keeping focus sessions running: the sidebar footer, a focus's
// quiet status line, and the trigger of the last attempt. One literal table per vocabulary, each checked
// against `allCases`, so a new daemon word added to an enum fails here until someone words it.
//
// No wall clock and no machine time zone: a fixed `now`, and a calendar pinned to America/Chicago.

final class SessionAutostartCopyTests: XCTestCase {

    // MARK: Fixed time

    private var chicago: Calendar = {
        var c = Calendar(identifier: .gregorian)
        c.timeZone = TimeZone(identifier: "America/Chicago")!
        return c
    }()

    private func utc(_ s: String) -> Date { ISO8601DateFormatter().date(from: s)! }

    /// Saturday 12 Dec 2026, 12:00 pm in Chicago (CST, UTC-6).
    private var now: Date { utc("2026-12-12T18:00:00Z") }
    /// 3:54 am the same day in Chicago.
    private var earlierToday: Date { utc("2026-12-12T09:54:00Z") }
    /// 2:07 pm on Dec 10 in Chicago.
    private var twoDaysAgo: Date { utc("2026-12-10T20:07:00Z") }

    private func line(outcome: AutostartOutcome?, failures: Int = 0, attemptedAt: Date? = nil,
                      next: Date? = nil, max: Int = 30) -> String? {
        SessionAutostartCopy.line(outcome: outcome, failures: failures, attemptedAt: attemptedAt,
                                  nextAttemptAfter: next, max: max, now: now, calendar: chicago)
    }

    private let dot = "\u{00B7}"

    // MARK: Footer

    func testFooterWordsEveryWaitingReason() {
        let table: [AutostartWaitingReason: String] = [
            .lowMemory:  "3 focuses waiting to start: low memory",
            .limit:      "3 focuses waiting to start: limit of 30 reached",
            .staggering: "Starting 3 focuses (one every 5 s)",
            .notReady:   "3 focuses waiting for the daemon to finish starting",
            .unknown:    "3 focuses waiting to start",
        ]
        XCTAssertEqual(Set(table.keys), Set(AutostartWaitingReason.allCases), "every reason is worded")
        for (reason, expected) in table {
            XCTAssertEqual(SessionAutostartCopy.footer(AutostartWaiting(count: 3, reason: reason), max: 30, staggerSecs: 5),
                           expected, "\(reason)")
        }
    }

    func testFooterSaysFocusForExactlyOne() {
        let table: [AutostartWaitingReason: String] = [
            .lowMemory:  "1 focus waiting to start: low memory",
            .limit:      "1 focus waiting to start: limit of 12 reached",
            .staggering: "Starting 1 focus (one every 2 s)",
            .notReady:   "1 focus waiting for the daemon to finish starting",
            .unknown:    "1 focus waiting to start",
        ]
        XCTAssertEqual(Set(table.keys), Set(AutostartWaitingReason.allCases))
        for (reason, expected) in table {
            XCTAssertEqual(SessionAutostartCopy.footer(AutostartWaiting(count: 1, reason: reason), max: 12, staggerSecs: 2),
                           expected, "\(reason)")
        }
    }

    // MARK: A focus's line, by outcome

    func testEveryOutcomeHasExactlyOneLine() {
        // A floor outcome says something only after a failure, so it is given one here.
        let table: [AutostartOutcome: String?] = [
            .started:           nil,
            .alreadyRunning:    nil,
            .deferredNotReady:  nil,
            .deferredLowMemory: "Waiting to start: low memory",
            .floor:             "Start failed \(dot) next try 3:54 am",
            .limit:             "Not started: limit of 30 reached",
            .crashLoop:         "Not restarted: keeps crashing \(dot) open the focus to try again",
            .failed:            "Last start failed Dec 10, 2:07 pm",
            .notEligible:       nil,
            .optedOut:          nil,
            .stoppedByUser:     "Stopped \(dot) starts again when the daemon restarts",
            .unknown:           nil,
        ]
        XCTAssertEqual(Set(table.keys), Set(AutostartOutcome.allCases), "every outcome is worded (or deliberately silent)")
        for (outcome, expected) in table {
            XCTAssertEqual(line(outcome: outcome, failures: 2, attemptedAt: twoDaysAgo, next: earlierToday),
                           expected, "\(outcome)")
        }
    }

    func testNoOutcomeSaysNothing() {
        XCTAssertNil(line(outcome: nil, failures: 0))
    }

    func testTheLimitLineNamesTheLimit() {
        XCTAssertEqual(line(outcome: .limit, max: 8), "Not started: limit of 8 reached")
    }

    func testAFloorWithNoFailureBehindItSaysNothing() {
        XCTAssertNil(line(outcome: .floor, failures: 0, next: earlierToday))
    }

    // MARK: Times

    func testATimeLaterTodayIsJustTheClock() {
        XCTAssertEqual(line(outcome: .failed, failures: 1, attemptedAt: earlierToday), "Last start failed 3:54 am")
    }

    func testATimeOnAnotherDayCarriesTheDate() {
        XCTAssertEqual(line(outcome: .failed, failures: 1, attemptedAt: twoDaysAgo), "Last start failed Dec 10, 2:07 pm")
    }

    func testTheDayIsJudgedInTheCalendarsZoneNotUTC() {
        // 11:30 pm Dec 11 in Chicago is already Dec 12 in UTC: still "yesterday" to the operator.
        let lateLastNight = utc("2026-12-12T05:30:00Z")
        XCTAssertEqual(line(outcome: .failed, failures: 1, attemptedAt: lateLastNight), "Last start failed Dec 11, 11:30 pm")
        // 9:00 pm Dec 12 in Chicago is Dec 13 in UTC: still today.
        let tonight = utc("2026-12-13T03:00:00Z")
        XCTAssertEqual(line(outcome: .failed, failures: 1, attemptedAt: tonight), "Last start failed 9:00 pm")
    }

    func testNextTryUsesTheSameTimeRule() {
        XCTAssertEqual(line(outcome: .floor, failures: 1, next: twoDaysAgo), "Start failed \(dot) next try Dec 10, 2:07 pm")
        XCTAssertEqual(line(outcome: .floor, failures: 1, next: earlierToday), "Start failed \(dot) next try 3:54 am")
    }

    // MARK: A focus's line, by entry

    private func entry(outcome: AutostartOutcome? = nil, held: AutostartHold? = nil, failures: Int = 0) -> AutostartEntry {
        AutostartEntry(tag: "t", eligible: true, lastAttemptAt: twoDaysAgo, lastOutcome: outcome, held: held,
                       failures: failures, nextAttemptAfter: earlierToday)
    }

    private func line(keepRunning: Bool = true, entry: AutostartEntry?) -> String? {
        SessionAutostartCopy.line(keepRunning: keepRunning, entry: entry, max: 30, now: now, calendar: chicago)
    }

    func testAFocusOptedOutSaysSoWhateverItsOutcome() {
        XCTAssertEqual(line(keepRunning: false, entry: nil), "Not kept running")
        for outcome in AutostartOutcome.allCases {
            XCTAssertEqual(line(keepRunning: false, entry: entry(outcome: outcome)), "Not kept running", "\(outcome)")
        }
        XCTAssertEqual(line(keepRunning: false, entry: entry(outcome: .started, held: .crashLoop)), "Not kept running")
    }

    func testAHeldFocusSaysItKeepsCrashingWhateverItsOutcome() {
        let crash = "Not restarted: keeps crashing \(dot) open the focus to try again"
        for outcome in [nil, .started, .failed, .floor, .deferredLowMemory, .crashLoop] as [AutostartOutcome?] {
            XCTAssertEqual(line(entry: entry(outcome: outcome, held: .crashLoop, failures: 3)), crash, "\(String(describing: outcome))")
        }
    }

    func testAnUnknownHoldSaysNothingOnItsOwn() {
        XCTAssertNil(line(entry: entry(outcome: .started, held: .unknown)))
        XCTAssertNil(line(entry: entry(outcome: nil, held: .unknown)))
    }

    func testKeptRunningFocusWithNoEntryOrOptedOutOutcomeSaysNothing() {
        XCTAssertNil(line(entry: nil), "the daemon has not reported this focus")
        XCTAssertNil(line(entry: entry(outcome: .optedOut)), "the focus's own flag says this, not the daemon's word")
        XCTAssertNil(line(entry: entry(outcome: .floor, failures: 0)))
    }

    func testAKeptRunningFocusFollowsItsEntrysOutcome() {
        XCTAssertEqual(line(entry: entry(outcome: .deferredLowMemory)), "Waiting to start: low memory")
        XCTAssertEqual(line(entry: entry(outcome: .failed, failures: 1)), "Last start failed Dec 10, 2:07 pm")
        XCTAssertEqual(line(entry: entry(outcome: .floor, failures: 1)), "Start failed \(dot) next try 3:54 am")
    }

    func testAQueuedFocusSaysItIsWaitingAndWhyWhetherOrNotItWasEverAttempted() {
        let table: [AutostartWaitingReason: String] = [
            .lowMemory:  "Waiting for memory",
            .limit:      "Waiting to start: limit of 30 reached",
            .staggering: "Waiting to start: next in line",
            .notReady:   "Waiting for the daemon to finish starting",
            .unknown:    "Waiting to start",
        ]
        XCTAssertEqual(Set(table.keys), Set(AutostartWaitingReason.allCases), "every reason is worded")
        for (reason, expected) in table {
            let never = AutostartEntry(tag: "t", eligible: true, waiting: reason)
            XCTAssertEqual(SessionAutostartCopy.line(keepRunning: true, entry: never, max: 30, now: now, calendar: chicago),
                           expected, "\(reason)")
        }
    }

    func testAFocusTheUserOptedOutOfSaysSoEvenWhenTheDaemonListsItWaiting() {
        let e = AutostartEntry(tag: "t", eligible: true, waiting: .lowMemory)
        XCTAssertEqual(SessionAutostartCopy.line(keepRunning: false, entry: e, max: 30, now: now, calendar: chicago),
                       "Not kept running")
    }

    // MARK: Trigger

    func testEveryTriggerHasExactlyOneWording() {
        let table: [AutostartTrigger: String] = [
            .boot:    "when the daemon started",
            .notice:  "for a waiting notice",
            .sweep:   "by the daemon's periodic check",
            .unknown: "for a reason this app does not know",
        ]
        XCTAssertEqual(Set(table.keys), Set(AutostartTrigger.allCases), "every trigger is worded")
        for (trigger, expected) in table {
            XCTAssertEqual(SessionAutostartCopy.trigger(trigger), expected, "\(trigger)")
        }
    }

    // MARK: Menu words

    func testMenuItemAndTooltipWords() {
        XCTAssertEqual(SessionAutostartCopy.keepRunningTitle, "Keep Session Running")
        XCTAssertEqual(SessionAutostartCopy.needsNewerDaemon, "Needs a newer Nostromo daemon")
    }
}
