// DiagSenderTests — when a performance snapshot goes to the paired Mac, against a manual clock.
// Nothing is sent unless sharing is on, the primary has the feature, the app is connected and (for the
// periodic send) in the foreground; every 5 minutes; "Send now" at most once per 20 s; the status comes
// only from the daemon's answer to the matching seq.

import XCTest
@testable import NostromoKit

final class DiagSenderTests: XCTestCase {
    private var clock: ManualDiagClock!
    private var sent: [ClientDiagnosticsReport] = []
    private var accept = true
    private var sender: DiagSender!

    private let periodic: UInt64 = 300_000

    override func setUp() {
        clock = ManualDiagClock()
        sent = []
        accept = true
        sender = DiagSender(
            clock: clock,
            snapshot: { DiagRecorder(clock: ManualDiagClock(), isEnabled: true).snapshot(reason: $0, identity: diagTestIdentity) },
            send: { [unowned self] in
                guard accept else { return false }
                sent.append($0)
                return true
            })
    }

    private func makeEligible() {
        sender.shareEnabled = true
        sender.featurePresent = true
        sender.connected = true
        sender.foreground = true
    }

    /// Ticks once a second for `ms`, as the app's sampler does.
    private func run(ms: UInt64) {
        var elapsed: UInt64 = 0
        while elapsed < ms { clock.advance(ms: 1_000); elapsed += 1_000; sender.tick() }
    }

    // MARK: - Nothing sent unless every condition holds

    func testNothingIsSentWhileSharingIsOff() {
        makeEligible(); sender.shareEnabled = false
        run(ms: periodic * 2)
        XCTAssertFalse(sender.sendNow())
        XCTAssertTrue(sent.isEmpty)
    }

    func testNothingIsSentWhenThePrimaryLacksTheFeature() {
        makeEligible(); sender.featurePresent = false
        run(ms: periodic * 2)
        XCTAssertFalse(sender.sendNow())
        XCTAssertTrue(sent.isEmpty)
    }

    func testNothingIsSentWhileDisconnected() {
        makeEligible(); sender.connected = false
        run(ms: periodic * 2)
        XCTAssertFalse(sender.sendNow())
        XCTAssertTrue(sent.isEmpty)
    }

    func testNothingIsSentOnTheTimerInTheBackground() {
        makeEligible(); sender.foreground = false
        run(ms: periodic * 2)
        XCTAssertTrue(sent.isEmpty)
    }

    // MARK: - Periodic

    func testAPeriodicReportGoesFiveMinutesAfterTheFirstEligibleMomentAndNotBefore() {
        makeEligible()
        sender.tick()
        run(ms: periodic - 1_000)
        XCTAssertTrue(sent.isEmpty, "not before five minutes")
        run(ms: 1_000)
        XCTAssertEqual(sent.count, 1)
        XCTAssertEqual(sent.first?.snapshot.reason, .periodic)
    }

    func testPeriodicReportsRepeatEveryFiveMinutesFromTheLastSend() {
        makeEligible()
        sender.tick()
        run(ms: periodic)
        XCTAssertEqual(sent.count, 1)
        run(ms: periodic - 1_000)
        XCTAssertEqual(sent.count, 1)
        run(ms: 1_000)
        XCTAssertEqual(sent.count, 2)
        XCTAssertEqual(sent.map(\.seq), [1, 2])
    }

    func testBecomingEligibleLateStartsTheFiveMinutesThen() {
        clock.advance(ms: 3_600_000)
        makeEligible()
        sender.tick()
        run(ms: periodic - 1_000)
        XCTAssertTrue(sent.isEmpty)
        run(ms: 1_000)
        XCTAssertEqual(sent.count, 1)
    }

    // MARK: - Send now

    func testSendNowSendsAtOnceAsAManualReport() {
        makeEligible()
        XCTAssertTrue(sender.sendNow())
        XCTAssertEqual(sent.count, 1)
        XCTAssertEqual(sent.first?.snapshot.reason, .manual)
    }

    func testSendNowIsThrottledToOncePerTwentySeconds() {
        makeEligible()
        XCTAssertTrue(sender.sendNow())
        clock.advance(ms: 19_999)
        XCTAssertFalse(sender.sendNow())
        XCTAssertEqual(sent.count, 1)
        clock.advance(ms: 1)
        XCTAssertTrue(sender.sendNow())
        XCTAssertEqual(sent.count, 2)
    }

    func testSendNowIsThrottledAfterAPeriodicSendToo() {
        makeEligible()
        sender.tick()
        run(ms: periodic)
        XCTAssertEqual(sent.count, 1)
        clock.advance(ms: 5_000)
        XCTAssertFalse(sender.sendNow())
    }

    func testAManualSendRestartsThePeriodicClock() {
        makeEligible()
        sender.tick()
        run(ms: 200_000)
        XCTAssertTrue(sender.sendNow())
        run(ms: periodic - 1_000)
        XCTAssertEqual(sent.count, 1, "five minutes count from the manual send")
        run(ms: 1_000)
        XCTAssertEqual(sent.count, 2)
    }

    // MARK: - Sequence numbers and answers

    func testSeqNumbersAreConsecutiveFromOne() {
        makeEligible()
        for _ in 0..<3 {
            XCTAssertTrue(sender.sendNow())
            clock.advance(ms: 20_000)
        }
        XCTAssertEqual(sent.map(\.seq), [1, 2, 3])
    }

    func testAnAnswerForAnOldSeqIsIgnored() {
        makeEligible()
        XCTAssertTrue(sender.sendNow())
        let first = sent[0].seq
        clock.advance(ms: 20_000)
        XCTAssertTrue(sender.sendNow())
        sender.handleResult(seq: first, outcome: .stored)
        XCTAssertNil(sender.lastOutcome)
        XCTAssertEqual(sender.status, .sending, "the newer report is still waiting")
    }

    func testAnAnswerForAnUnsentSeqIsIgnored() {
        makeEligible()
        sender.handleResult(seq: 99, outcome: .stored)
        XCTAssertNil(sender.lastOutcome)
        XCTAssertEqual(sender.status, .idle)
    }

    func testTheMatchingAnswerUpdatesTheLastOutcomeAndMarksDelivered() {
        makeEligible()
        XCTAssertTrue(sender.sendNow())
        clock.advance(ms: 2_000)
        sender.handleResult(seq: sent[0].seq, outcome: .stored)
        XCTAssertEqual(sender.lastOutcome?.seq, sent[0].seq)
        XCTAssertEqual(sender.lastOutcome?.outcome, .stored)
        XCTAssertEqual(sender.status, .delivered(atMs: clock.nowMs))
    }

    func testARefusalIsReportedAsRejectedWithItsOutcome() {
        makeEligible()
        XCTAssertTrue(sender.sendNow())
        sender.handleResult(seq: sent[0].seq, outcome: .oversize)
        XCTAssertEqual(sender.status, .rejected(.oversize))
    }

    func testTheSameAnswerTwiceChangesNothingTheSecondTime() {
        makeEligible()
        XCTAssertTrue(sender.sendNow())
        let seq = sent[0].seq
        sender.handleResult(seq: seq, outcome: .stored)
        clock.advance(ms: 5_000)
        sender.handleResult(seq: seq, outcome: .invalid)
        XCTAssertEqual(sender.lastOutcome?.outcome, .stored)
    }

    // MARK: - Rate limiting

    func testRateLimitedMakesTheNextPeriodicSendWaitAnotherMinute() {
        makeEligible()
        sender.tick()
        run(ms: periodic)
        XCTAssertEqual(sent.count, 1)
        // The daemon answers late, so the 60 s backoff ends after the next regular due time.
        run(ms: periodic - 10_000)
        sender.handleResult(seq: sent[0].seq, outcome: .rateLimited)
        XCTAssertEqual(sender.status, .busy)
        run(ms: 55_000)   // past the five minutes, inside the 60 s backoff
        XCTAssertEqual(sent.count, 1, "still waiting out the backoff")
        run(ms: 10_000)
        XCTAssertEqual(sent.count, 2)
    }

    // MARK: - Status without an answer

    func testStatusIsSendingThenSentNoAnswerYetAfterTenSecondsAndNeverDelivered() {
        makeEligible()
        XCTAssertEqual(sender.status, .idle)
        XCTAssertTrue(sender.sendNow())
        XCTAssertEqual(sender.status, .sending)
        clock.advance(ms: 9_999)
        XCTAssertEqual(sender.status, .sending)
        clock.advance(ms: 1)
        XCTAssertEqual(sender.status, .sentNoAnswerYet)
        clock.advance(ms: 3_600_000)
        XCTAssertEqual(sender.status, .sentNoAnswerYet)
        XCTAssertNil(sender.lastOutcome)
    }

    // MARK: - A send that did not go out

    func testASendThatReturnsFalseIsNotCounted() {
        makeEligible()
        accept = false
        XCTAssertFalse(sender.sendNow())
        XCTAssertEqual(sender.status, .idle)
        accept = true
        XCTAssertTrue(sender.sendNow(), "no throttle from a send that never left")
        XCTAssertEqual(sent.count, 1)
    }

    func testAFailedPeriodicSendIsRetriedOnTheNextTick() {
        makeEligible()
        sender.tick()
        accept = false
        run(ms: periodic)
        XCTAssertTrue(sent.isEmpty)
        accept = true
        run(ms: 1_000)
        XCTAssertEqual(sent.count, 1)
    }
}
