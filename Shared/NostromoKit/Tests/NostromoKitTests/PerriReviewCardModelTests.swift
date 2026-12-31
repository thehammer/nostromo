// NostromoKit — PerriReviewCardModelTests.swift
//
// What the phone's Perri review card says and offers for one Mac (`PerriReviewCardModel`). Pure: a fixed
// `now` and a fixed time zone, no wall clock. What these guard:
//   * the rows and their order of precedence: a work Mac says only that details stay on it; a Mac that is
//     away is never shown as reviewing from a stale projection; then queued, running, done, failed, none;
//   * Start is offered only on a quiet Mac, to a device that holds Act and was accepted, with the gate
//     open, and is disabled while the link is down or Face ID is up;
//   * with nothing waiting there is no Start, and the card says so; it says so only of a current frame;
//   * after `started` the card never goes back to idle while the projection lags, however long it lags;
//   * a start that did not happen says why, in words, and only where Start is offered again;
//   * the link being down is "Last known", never "the Mac went to sleep".

import XCTest
@testable import NostromoKit

final class PerriReviewCardModelTests: XCTestCase {

    private typealias Line = PerriReviewCardModel.Line
    private typealias Control = PerriReviewCardModel.Control
    private typealias Phase = PerriStartAttempt.Phase

    // MARK: - Times (America/Chicago)

    private let chicago = TimeZone(identifier: "America/Chicago")!
    private let tokyo = TimeZone(identifier: "Asia/Tokyo")!

    /// 2026-12-29, 3:00 pm in Chicago.
    private let nowMs: Int64 = 1_798_578_000_000
    /// The same day, 2:05 pm.
    private let at205: Int64 = 1_798_574_700_000
    /// The day before, 2:05 pm.
    private let yesterday205: Int64 = 1_798_488_300_000

    private func date(_ ms: Int64) -> Date { Date(timeIntervalSince1970: TimeInterval(ms) / 1000) }

    private let minute: Int64 = 60_000

    // MARK: - Projections and inputs

    private func makeRun(_ state: PerriDeviceRunState, id: String = "run-1",
                         failure: PerriDeviceRunFailure? = nil, startedAtMs: Int64? = nil,
                         updatedAtMs: Int64? = nil, endedAtMs: Int64? = nil, total: Int = 27, reviewed: Int = 6,
                         decided: Int = 21, leftForHost: Int = 6, waiting: Int = 0) -> PerriDeviceRun {
        PerriDeviceRun(runId: id, state: state, failure: failure,
                       startedBy: PerriDeviceRunStarter(kind: .mac, name: "kobe"),
                       startedAtMs: startedAtMs ?? at205, updatedAtMs: updatedAtMs ?? at205, endedAtMs: endedAtMs,
                       total: total, reviewed: reviewed, decided: decided, leftForHost: leftForHost,
                       waiting: waiting)
    }

    private func projection(_ run: PerriDeviceRun? = nil, gate: PerriDeviceGate = .open, queue: Int = 27,
                            updatedAtMs: Int64? = nil) -> PerriDeviceState {
        PerriDeviceState(gate: gate, queueCount: queue, run: run, updatedAtMs: updatedAtMs ?? at205)
    }

    private func input(_ projection: PerriDeviceState?, host: String = "kobe", egress: HostEgress = .personal,
                       isAway: Bool = false, lastSeen: Date? = nil, isCurrent: Bool = true,
                       holdsAct: Bool = true, isAccepted: Bool = true, device: String = "iPhone",
                       attempt: Phase? = nil, nowMs: Int64? = nil,
                       timeZone: TimeZone? = nil) -> PerriReviewCardInput {
        PerriReviewCardInput(host: host, egress: egress, isAway: isAway, lastSeen: lastSeen, isCurrent: isCurrent,
                             projection: projection, holdsAct: holdsAct, isAccepted: isAccepted, device: device,
                             attempt: attempt.map { PerriStartAttempt(id: "tap-1", phase: $0) },
                             now: date(nowMs ?? self.nowMs), timeZone: timeZone ?? chicago)
    }

    private func assertCard(_ input: PerriReviewCardInput, _ lines: [Line], _ control: Control,
                            _ message: String = "", file: StaticString = #filePath, line: UInt = #line) {
        guard let card = PerriReviewCardModel(input) else {
            XCTFail("no card. \(message)", file: file, line: line)
            return
        }
        XCTAssertEqual(card.lines, lines, message, file: file, line: line)
        XCTAssertEqual(card.control, control, message, file: file, line: line)
    }

    private let noControl = PerriReviewCardModel.Control.none
    private let enabled = PerriReviewCardModel.Control.start(isEnabled: true)
    private let disabled = PerriReviewCardModel.Control.start(isEnabled: false)

    private func status(_ text: String) -> Line { Line(.status, text) }
    private func detail(_ text: String) -> Line { Line(.detail, text) }
    private func blocked(_ text: String) -> Line { Line(.blocked, text) }
    private func notStarted(_ text: String) -> Line { Line(.notStarted, text) }
    private let lastKnown = PerriReviewCardModel.Line(.lastKnown, "Last known")
    /// What an ended run adds while pull requests wait.
    private let stillWaiting = PerriReviewCardModel.Line(.detail, "Perri on kobe · 27 PRs waiting")
    private let nothingWaiting = "Perri on kobe · Nothing waiting"

    /// The rows that behave as idle (6 to 9), with the lines each one draws.
    private var idleRows: [(name: String, projection: PerriDeviceState, lines: [Line])] {
        [
            ("no run", projection(), [status("Perri on kobe · 27 PRs waiting")]),
            ("done", projection(makeRun(.done, endedAtMs: at205)),
             [status("Done · 21 decided, 6 left for kobe · 2:05 pm"), stillWaiting]),
            ("done with decisions", projection(makeRun(.done, endedAtMs: at205, waiting: 3)),
             [status("Waiting for you · 3 decisions"), detail("Done · 21 decided, 6 left for kobe · 2:05 pm"),
              stillWaiting]),
            ("failed", projection(makeRun(.failed, failure: .perriStopped, endedAtMs: at205)),
             [status("Failed · Perri stopped unexpectedly · 2:05 pm"), stillWaiting]),
        ]
    }

    /// The rows where a review is under way.
    private var busyRows: [(name: String, projection: PerriDeviceState, lines: [Line])] {
        [
            ("queued", projection(makeRun(.queued)),
             [status("Queued · 2:05 pm"), detail("Perri is starting on kobe")]),
            ("running", projection(makeRun(.running, waiting: 3)),
             [status("Reviewing · 6 of 27 · since 2:05 pm"), detail("3 decisions waiting")]),
        ]
    }

    // MARK: - No card

    func testAPersonalMacThatHasSentNoProjectionHasNoCard() {
        XCTAssertNil(PerriReviewCardModel(input(nil)))
        XCTAssertNil(PerriReviewCardModel(input(nil, isAway: true, lastSeen: date(at205))))
        XCTAssertNil(PerriReviewCardModel(input(nil, attempt: .sending)))
    }

    // MARK: - Row 1: a work Mac

    func testAWorkMacSaysOnlyThatDetailsStayOnItWhateverElseIsKnown() {
        let cases: [(String, PerriReviewCardInput)] = [
            ("no projection", input(nil, egress: .work)),
            ("a projection", input(projection(), egress: .work)),
            ("a running review", input(projection(makeRun(.running, waiting: 3)), egress: .work)),
            ("away with a running review", input(projection(makeRun(.running)), egress: .work, isAway: true)),
            ("a refused attempt", input(projection(), egress: .work, attempt: .refused(.egressMetadata))),
            ("a start under way", input(projection(), egress: .work, attempt: .sending)),
            ("a started run", input(projection(), egress: .work, attempt: .started(runId: "run-9", atMs: at205))),
            ("no Act", input(projection(), egress: .work, holdsAct: false)),
        ]
        for (name, input) in cases {
            assertCard(input, [status("Perri on kobe · Details stay on kobe")], noControl, name)
        }
    }

    // MARK: - Rows 2 and 3: the Mac is away

    func testAMacThatWentAwayDuringAReviewIsNeverShownAsReviewingFromTheStaleProjection() {
        for row in busyRows {
            assertCard(input(row.projection, isAway: true),
                       [status("kobe went to sleep during the review"), detail("Last seen 2:05 pm")],
                       noControl, row.name)
        }
    }

    func testAnAwayMacWithNoReviewUnderWayIsNotReachableAndOffersNoStart() {
        var rows = idleRows.map { (name: $0.name, projection: $0.projection) }
        rows.append(("an unknown run state", projection(makeRun(.unknown))))
        for row in rows {
            assertCard(input(row.projection, isAway: true),
                       [status("kobe is not reachable"), detail("Last seen 2:05 pm")], noControl, row.name)
        }
        assertCard(input(projection(), isAway: true, holdsAct: false),
                   [status("kobe is not reachable"), detail("Last seen 2:05 pm")], noControl, "without Act")
    }

    func testLastSeenIsTheLaterOfWhatThePrimarySaidAndTheProjectionsOwnTime() {
        let cases: [(name: String, lastSeen: Date?, updatedAtMs: Int64, expected: String)] = [
            ("the primary's is later", date(at205 + 10 * minute), at205, "Last seen 2:15 pm"),
            ("the projection's is later", date(at205 - 10 * minute), at205, "Last seen 2:05 pm"),
            ("the primary said nothing", nil, at205, "Last seen 2:05 pm"),
            ("another day", nil, yesterday205, "Last seen Dec 28, 2:05 pm"),
        ]
        for c in cases {
            assertCard(input(projection(updatedAtMs: c.updatedAtMs), isAway: true, lastSeen: c.lastSeen),
                       [status("kobe is not reachable"), detail(c.expected)], noControl, c.name)
        }
    }

    // MARK: - Rows 4 and 5: queued and running

    func testAQueuedRunSaysWhenItWasQueuedAndThatPerriIsStarting() {
        let queued = makeRun(.queued, startedAtMs: at205, updatedAtMs: at205 + 10 * minute)

        assertCard(input(projection(queued)),
                   [status("Queued · 2:05 pm"), detail("Perri is starting on kobe")], noControl)
    }

    func testARunningReviewSaysHowFarItIsSinceWhenAndHowManyDecisionsWait() {
        let cases: [(waiting: Int, detailLines: [String])] = [
            (3, ["3 decisions waiting"]),
            (1, ["1 decision waiting"]),
            (0, []),
        ]
        for c in cases {
            let running = makeRun(.running, updatedAtMs: at205 + 10 * minute, waiting: c.waiting)
            assertCard(input(projection(running)),
                       [status("Reviewing · 6 of 27 · since 2:05 pm")] + c.detailLines.map { detail($0) },
                       noControl, "\(c.waiting) waiting")
        }
    }

    func testAReviewUnderWayOffersNoStartAndSaysNothingAboutWhyADeviceCouldNot() {
        for row in busyRows {
            assertCard(input(row.projection, holdsAct: false, isAccepted: false), row.lines, noControl, row.name)
        }
    }

    // MARK: - Rows 6 to 9: idle

    func testADoneRunWithDecisionsSaysTheyWaitForYouAndOffersStart() {
        let done = makeRun(.done, endedAtMs: at205, waiting: 3)
        assertCard(input(projection(done)),
                   [status("Waiting for you · 3 decisions"), detail("Done · 21 decided, 6 left for kobe · 2:05 pm"),
                    stillWaiting],
                   enabled)

        let one = makeRun(.done, endedAtMs: at205, waiting: 1)
        assertCard(input(projection(one)),
                   [status("Waiting for you · 1 decision"), detail("Done · 21 decided, 6 left for kobe · 2:05 pm"),
                    stillWaiting],
                   enabled, "singular at one")
    }

    func testADoneRunWithNothingWaitingSaysWhatWasDecidedAndOffersStart() {
        assertCard(input(projection(makeRun(.done, endedAtMs: at205))),
                   [status("Done · 21 decided, 6 left for kobe · 2:05 pm"), stillWaiting], enabled)
    }

    func testADoneOrFailedRunIsTimedByWhenItEndedElseWhenItWasLastUpdated() {
        let later = at205 + 45 * minute
        let ended = makeRun(.done, updatedAtMs: later, endedAtMs: at205)
        assertCard(input(projection(ended)), [status("Done · 21 decided, 6 left for kobe · 2:05 pm"), stillWaiting], enabled)

        let unended = makeRun(.done, startedAtMs: at205 - 30 * minute, updatedAtMs: at205)
        assertCard(input(projection(unended)), [status("Done · 21 decided, 6 left for kobe · 2:05 pm"), stillWaiting], enabled)

        let failedUnended = makeRun(.failed, failure: .perriStopped, startedAtMs: at205 - 30 * minute,
                                    updatedAtMs: at205)
        assertCard(input(projection(failedUnended)),
                   [status("Failed · Perri stopped unexpectedly · 2:05 pm"), stillWaiting], enabled)
    }

    func testEveryFailureSaysWhatWentWrongInWordsAndOffersStart() {
        let cases: [(PerriDeviceRunFailure?, String)] = [
            (.githubUnreachable, "GitHub is not reachable from kobe"),
            (.claudeUnavailable, "Claude is not available on kobe"),
            (.perriStopped, "Perri stopped unexpectedly"),
            (.perriDisabled, "Perri is not set up on kobe"),
            (.unknown, "Perri stopped unexpectedly"),
            (nil, "Perri stopped unexpectedly"),
        ]
        for (failure, words) in cases {
            assertCard(input(projection(makeRun(.failed, failure: failure, endedAtMs: at205))),
                       [status("Failed · \(words) · 2:05 pm"), stillWaiting], enabled, "\(String(describing: failure))")
        }
    }

    func testAQuietMacSaysHowManyPullRequestsWaitAndOffersStart() {
        let cases: [(queue: Int, text: String)] = [
            (27, "Perri on kobe · 27 PRs waiting"),
            (1, "Perri on kobe · 1 PR waiting"),
        ]
        for c in cases {
            assertCard(input(projection(queue: c.queue)), [status(c.text)], enabled, "\(c.queue)")
        }
    }

    func testAShutGateSaysNoCountBecauseTheMacSendsNone() {
        let gates: [(PerriDeviceGate, String)] = [
            (.switchedOff, "Perri from devices is off on kobe"),
            (.perriOff, "Perri is not set up on kobe"),
            (.unknown, "Start it on kobe"),
        ]
        for (gate, why) in gates {
            assertCard(input(projection(gate: gate, queue: 0)),
                       [status("Perri on kobe"), blocked(why)], noControl, "\(gate)")
        }
    }

    // MARK: - Row 10: a run state this build does not know

    func testAnUnknownRunStateOffersNoStartBecauseItMightBeAReviewInProgress() {
        let unknown = projection(makeRun(.unknown))
        let lines = [status("Perri on kobe"), blocked("Start it on kobe")]

        assertCard(input(unknown), lines, noControl)
        assertCard(input(unknown, attempt: .refused(.rateLimited)), lines, noControl,
                   "with no Start there is nothing to say about the last one")
    }

    // MARK: - What stops a start

    func testTheFirstThingThatStopsAStartIsTheOneSaid() {
        let cases: [(holdsAct: Bool, isAccepted: Bool, gate: PerriDeviceGate, why: String)] = [
            (false, false, .switchedOff, "Start it on kobe"),
            (false, true, .open, "Start it on kobe"),
            (false, true, .perriOff, "Start it on kobe"),
            (true, false, .open, "kobe has not accepted this iPad"),
            (true, false, .switchedOff, "kobe has not accepted this iPad"),
            (true, false, .perriOff, "kobe has not accepted this iPad"),
            (true, true, .switchedOff, "Perri from devices is off on kobe"),
            (true, true, .perriOff, "Perri is not set up on kobe"),
            (true, true, .unknown, "Start it on kobe"),
        ]
        for c in cases {
            let done = makeRun(.done, endedAtMs: at205)
            let waiting = c.gate == .open ? [stillWaiting] : []
            assertCard(input(projection(done, gate: c.gate), holdsAct: c.holdsAct, isAccepted: c.isAccepted,
                             device: "iPad"),
                       [status("Done · 21 decided, 6 left for kobe · 2:05 pm")] + waiting + [blocked(c.why)], noControl,
                       "act \(c.holdsAct), accepted \(c.isAccepted), gate \(c.gate)")
        }
    }

    func testEveryIdleRowSaysWhyThisDeviceCannotStart() {
        for row in idleRows {
            assertCard(input(row.projection, holdsAct: false), row.lines + [blocked("Start it on kobe")],
                       noControl, row.name)
            assertCard(input(row.projection, isAccepted: false),
                       row.lines + [blocked("kobe has not accepted this iPhone")], noControl, row.name)
        }
    }

    // MARK: - Nothing to review

    /// The idle rows with an empty queue: the lines each draws from a current frame, and from a last-known one
    /// (which never claims that nothing is waiting).
    private var emptyRows: [(name: String, projection: PerriDeviceState, current: [Line], stale: [Line])] {
        let nothing = detail(nothingWaiting)
        let done = [status("Done · 21 decided, 6 left for kobe · 2:05 pm")]
        let decisions = [status("Waiting for you · 3 decisions"), detail("Done · 21 decided, 6 left for kobe · 2:05 pm")]
        let failed = [status("Failed · Perri stopped unexpectedly · 2:05 pm")]
        return [
            ("no run", projection(queue: 0), [status(nothingWaiting)], [status("Perri on kobe · 0 PRs waiting")]),
            ("done", projection(makeRun(.done, endedAtMs: at205), queue: 0), done + [nothing], done),
            ("done with decisions", projection(makeRun(.done, endedAtMs: at205, waiting: 3), queue: 0),
             decisions + [nothing], decisions),
            ("failed", projection(makeRun(.failed, failure: .perriStopped, endedAtMs: at205), queue: 0),
             failed + [nothing], failed),
        ]
    }

    func testTheNothingWaitingWordsNameTheMac() {
        XCTAssertEqual(ActCopy.perriNothingWaiting("kobe"), nothingWaiting)
    }

    func testWithNothingWaitingThereIsNoStartAndTheCardSaysSo() {
        for row in emptyRows {
            assertCard(input(row.projection), row.current, noControl, row.name)
            var reconnecting = input(row.projection)
            reconnecting.canSend = false
            assertCard(reconnecting, row.current, noControl, "\(row.name), cannot send")
        }
    }

    func testALastKnownEmptyQueueIsNotSaidToBeEmptyAndStartStaysDisabled() {
        for row in emptyRows {
            assertCard(input(row.projection, isCurrent: false), row.stale + [lastKnown], disabled, row.name)
        }
    }

    func testWithNothingWaitingADeviceThatCannotStartIsStillToldWhy() {
        for row in emptyRows {
            assertCard(input(row.projection, holdsAct: false), row.current + [blocked("Start it on kobe")],
                       noControl, row.name)
            assertCard(input(row.projection, isAccepted: false),
                       row.current + [blocked("kobe has not accepted this iPhone")], noControl, row.name)
        }
    }

    func testWithNothingWaitingAnEarlierTapSaysNothing() {
        let phases: [Phase] = [.authenticating, .refused(.rateLimited), .refused(.mayHaveReached), .notSent, .noAnswer]
        for row in emptyRows {
            for phase in phases {
                assertCard(input(row.projection, attempt: phase), row.current, noControl, "\(row.name), \(phase)")
            }
        }
    }

    func testATapAlreadyInFlightStillShowsStartingWithNothingWaiting() {
        for row in emptyRows {
            assertCard(input(row.projection, attempt: .sending), [status("Starting on kobe…")], .starting, row.name)
        }
    }

    func testAReviewThatCaughtUpAndLeftNothingSaysNothingIsWaiting() {
        let done = makeRun(.done, id: "run-new", endedAtMs: at205)
        assertCard(input(projection(done, queue: 0), attempt: started()),
                   [status("Done · 21 decided, 6 left for kobe · 2:05 pm"), detail(nothingWaiting)], noControl)
    }

    func testAnEmptyQueueChangesNothingWhileAReviewIsUnderWayOrItsStateIsUnknown() {
        assertCard(input(projection(makeRun(.queued), queue: 0)),
                   [status("Queued · 2:05 pm"), detail("Perri is starting on kobe")], noControl, "queued")
        assertCard(input(projection(makeRun(.running), queue: 0)),
                   [status("Reviewing · 6 of 27 · since 2:05 pm")], noControl, "running")
        assertCard(input(projection(makeRun(.unknown), queue: 0)),
                   [status("Perri on kobe"), blocked("Start it on kobe")], noControl, "unknown")
        assertCard(input(projection(queue: 0), isAway: true),
                   [status("kobe is not reachable"), detail("Last seen 2:05 pm")], noControl, "away")
    }

    // MARK: - An attempt on an idle card

    func testWhileFaceIDIsUpTheCardIsUnchangedAndStartIsDisabled() {
        for row in idleRows {
            assertCard(input(row.projection, attempt: .authenticating), row.lines, disabled, row.name)
        }
    }

    func testWhileAStartIsBeingSentTheCardSaysOnlyThat() {
        for row in idleRows {
            assertCard(input(row.projection, attempt: .sending), [status("Starting on kobe…")], .starting, row.name)
        }
    }

    func testAStartThatDidNotHappenKeepsTheRowOffersStartAgainAndSaysWhy() {
        let cases: [(Phase, String)] = [
            (.refused(.rateLimited), "Not started: Too many actions, wait a moment"),
            (.refused(nil), "Not started: kobe could not deliver it"),
            (.refused(.mayHaveReached), "It may have reached kobe. Check there before starting again."),
            (.notSent, "Not started: No connection"),
            (.noAnswer, "Not started: no answer from kobe"),
        ]
        for row in idleRows {
            for (phase, words) in cases {
                assertCard(input(row.projection, attempt: phase), row.lines + [notStarted(words)], enabled,
                           "\(row.name), \(phase)")
            }
        }
    }

    func testWhyAStartDidNotHappenIsNotSaidWhereThereIsNoStartToOfferAgain() {
        let phases: [Phase] = [.refused(.perriOff), .notSent, .noAnswer]
        for phase in phases {
            assertCard(input(projection(gate: .switchedOff, queue: 0), attempt: phase),
                       [status("Perri on kobe"), blocked("Perri from devices is off on kobe")], noControl, "\(phase)")
            assertCard(input(projection(), holdsAct: false, attempt: phase),
                       [status("Perri on kobe · 27 PRs waiting"), blocked("Start it on kobe")], noControl, "\(phase)")
        }
    }

    func testAReviewUnderWayWinsOverAnyAttemptThatIsNotStarted() {
        let phases: [Phase] = [.authenticating, .sending, .refused(.rateLimited), .notSent, .noAnswer]
        for row in busyRows {
            for phase in phases {
                assertCard(input(row.projection, attempt: phase), row.lines, noControl, "\(row.name), \(phase)")
            }
        }
    }

    func testAnAwayMacWinsOverAnyAttemptThatIsNotStarted() {
        let phases: [Phase] = [.authenticating, .sending, .refused(.hostUnreachable), .notSent, .noAnswer]
        for phase in phases {
            assertCard(input(projection(), isAway: true, attempt: phase),
                       [status("kobe is not reachable"), detail("Last seen 2:05 pm")], noControl, "\(phase)")
        }
    }

    // MARK: - After `started`, while the projection catches up

    private func started(_ runId: String = "run-new") -> Phase { .started(runId: runId, atMs: at205) }

    private var queuedAfterStarted: [Line] { [status("Queued · 2:05 pm"), detail("Perri is starting on kobe")] }

    /// Projections that have not caught up with a run started at 2:05.
    private var lagging: [(name: String, projection: PerriDeviceState)] {
        let before = at205 - 5 * minute
        let old = makeRun(.done, id: "run-old", startedAtMs: before - 30 * minute, updatedAtMs: before,
                          endedAtMs: before)
        return [
            ("no run, older than the start", projection(updatedAtMs: before)),
            ("an earlier run, older than the start", projection(old, updatedAtMs: before)),
            ("an earlier run, as old as the start", projection(old, updatedAtMs: at205)),
            ("an earlier failed run", projection(makeRun(.failed, id: "run-old", endedAtMs: before),
                                                  updatedAtMs: before)),
            ("newer, the gate open and still no run", projection(updatedAtMs: at205 + 1_000)),
        ]
    }

    func testAStartedRunReadsAsQueuedAndNeverIdleForAsLongAsTheProjectionLags() {
        let later: [(String, Int64)] = [
            ("1 s on", 1_000), ("4 s on", 4_000), ("6 s on", 6_000), ("10 minutes on", 10 * minute),
        ]
        for row in lagging {
            for (when, offset) in later {
                assertCard(input(row.projection, attempt: started(), nowMs: at205 + offset),
                           queuedAfterStarted, noControl, "\(row.name), \(when)")
            }
        }
    }

    func testAStartedRunWhoseMacGoesAwayBeforeTheProjectionCatchesUpWentToSleepDuringTheReview() {
        assertCard(input(projection(updatedAtMs: at205 - 5 * minute), isAway: true,
                         lastSeen: date(at205 + minute), attempt: started()),
                   [status("kobe went to sleep during the review"), detail("Last seen 2:06 pm")], noControl)
    }

    func testAStartedRunWithTheLinkDownStaysQueuedAsLastKnown() {
        assertCard(input(projection(updatedAtMs: at205 - 5 * minute), isCurrent: false, attempt: started()),
                   queuedAfterStarted + [lastKnown], noControl)
    }

    func testTheProjectionNamingTheStartedRunSupersedesTheAttemptEvenWhenItIsStampedEarlier() {
        let before = at205 - 5 * minute
        let running = makeRun(.running, id: "run-new", startedAtMs: at205, updatedAtMs: before, waiting: 0)
        assertCard(input(projection(running, updatedAtMs: before), attempt: started()),
                   [status("Reviewing · 6 of 27 · since 2:05 pm")], noControl, "running")

        let done = makeRun(.done, id: "run-new", endedAtMs: at205)
        assertCard(input(projection(done, updatedAtMs: before), attempt: started()),
                   [status("Done · 21 decided, 6 left for kobe · 2:05 pm"), stillWaiting], enabled, "already done")

        let failed = makeRun(.failed, id: "run-new", failure: .claudeUnavailable, endedAtMs: at205)
        assertCard(input(projection(failed, updatedAtMs: before), attempt: started()),
                   [status("Failed · Claude is not available on kobe · 2:05 pm"), stillWaiting], enabled,
                   "already failed")
    }

    func testANewerProjectionWithAnotherRunSupersedesTheAttempt() {
        let other = makeRun(.done, id: "run-other", endedAtMs: at205 + minute)

        assertCard(input(projection(other, updatedAtMs: at205 + minute), attempt: started()),
                   [status("Done · 21 decided, 6 left for kobe · 2:06 pm"), stillWaiting], enabled)
    }

    func testANewerProjectionWithAShutGateSupersedesTheAttempt() {
        let gates: [(PerriDeviceGate, String)] = [
            (.switchedOff, "Perri from devices is off on kobe"),
            (.perriOff, "Perri is not set up on kobe"),
            (.unknown, "Start it on kobe"),
        ]
        for (gate, why) in gates {
            assertCard(input(projection(gate: gate, queue: 0, updatedAtMs: at205 + minute), attempt: started()),
                       [status("Perri on kobe"), blocked(why)], noControl, "\(gate)")
        }
    }

    // MARK: - The link

    func testWithTheLinkDownEveryRowIsLastKnownAndStartIsDisabled() {
        for row in idleRows {
            assertCard(input(row.projection, isCurrent: false), row.lines + [lastKnown], disabled, row.name)
        }
        for row in busyRows {
            assertCard(input(row.projection, isCurrent: false), row.lines + [lastKnown], noControl, row.name)
        }
    }

    func testWhileAStartCannotGoOutStartIsDisabledAndTheCardIsStillCurrent() {
        for row in idleRows {
            var reconnecting = input(row.projection)
            reconnecting.canSend = false
            assertCard(reconnecting, row.lines, disabled, row.name)
        }
    }

    func testLastKnownIsTheLastLineAfterWhyTheLastStartFailed() {
        assertCard(input(projection(), isCurrent: false, attempt: .notSent),
                   [status("Perri on kobe · 27 PRs waiting"), notStarted("Not started: No connection"), lastKnown],
                   disabled)
    }

    func testTheLinkBeingDownIsNotTheMacBeingAway() {
        let running = projection(makeRun(.running))

        assertCard(input(running, isAway: false, isCurrent: false),
                   [status("Reviewing · 6 of 27 · since 2:05 pm"), lastKnown], noControl)
        assertCard(input(running, isAway: true),
                   [status("kobe went to sleep during the review"), detail("Last seen 2:05 pm")], noControl)
    }

    // MARK: - Times and names

    func testTimesAreTwelveHourInTheGivenZoneAndNameTheDayWhenItIsNotToday() {
        let cases: [(name: String, atMs: Int64, zone: TimeZone, expected: String)] = [
            ("morning", 1_798_556_820_000, chicago, "9:07 am"),
            ("noon", 1_798_567_200_000, chicago, "12:00 pm"),
            ("after midnight", 1_798_525_800_000, chicago, "12:30 am"),
            // 05:30 UTC on the 29th, as `now` is the 29th in UTC: the day is the zone's, not UTC's.
            ("late yesterday", 1_798_522_200_000, chicago, "Dec 28, 11:30 pm"),
            ("yesterday", yesterday205, chicago, "Dec 28, 2:05 pm"),
            ("another zone", at205, tokyo, "5:05 am"),
        ]
        for c in cases {
            assertCard(input(projection(makeRun(.done, endedAtMs: c.atMs)), timeZone: c.zone),
                       [status("Done · 21 decided, 6 left for kobe · \(c.expected)"), stillWaiting], enabled,
                       c.name)
        }
    }

    func testAQueuedOrRunningReviewFromAnotherDayNamesTheDay() {
        assertCard(input(projection(makeRun(.queued, startedAtMs: yesterday205))),
                   [status("Queued · Dec 28, 2:05 pm"), detail("Perri is starting on kobe")], noControl)
        assertCard(input(projection(makeRun(.running, startedAtMs: yesterday205))),
                   [status("Reviewing · 6 of 27 · since Dec 28, 2:05 pm")], noControl)
    }

    func testTheCardNamesTheMacItIsAbout() {
        assertCard(input(projection(), host: "studio"), [status("Perri on studio · 27 PRs waiting")], enabled)
        assertCard(input(projection(), host: "studio", attempt: .sending), [status("Starting on studio…")], .starting)
    }

    // MARK: - Accessibility

    func testTheAccessibilityLabelSaysEveryLinesWordsWithoutTheSeparators() throws {
        let inputs: [(String, PerriReviewCardInput)] = [
            ("running", input(projection(makeRun(.running, waiting: 3)))),
            ("done, refused, link down",
             input(projection(makeRun(.done, endedAtMs: yesterday205, waiting: 3)), isCurrent: false,
                   attempt: .refused(.rateLimited))),
            ("away", input(projection(makeRun(.running)), isAway: true)),
            ("work", input(projection(), egress: .work)),
            ("blocked", input(projection(), isAccepted: false)),
            ("starting", input(projection(), attempt: .sending)),
        ]
        // Punctuation between lines is the model's to choose; the words are not.
        func words(_ text: String) -> String {
            text.components(separatedBy: CharacterSet(charactersIn: " .,…·"))
                .filter { !$0.isEmpty }
                .joined(separator: " ")
        }
        for (name, input) in inputs {
            let card = try XCTUnwrap(PerriReviewCardModel(input), name)
            XCTAssertFalse(card.accessibilityLabel.contains("·"), "\(name): \(card.accessibilityLabel)")
            for line in card.lines {
                for part in line.text.components(separatedBy: " · ") {
                    XCTAssertTrue(words(card.accessibilityLabel).contains(words(part)),
                                  "\(name): \"\(part)\" is missing from \"\(card.accessibilityLabel)\"")
                }
            }
        }
    }

    // MARK: - The words of a start that did not happen

    func testEveryReasonAStartDidNotHappenIsSaidInWords() {
        let undelivered = "Not started: kobe could not deliver it"
        let cases: [(Phase, String)] = [
            (.refused(.hostUnreachable), "Not started: kobe is not reachable"),
            (.refused(.notAccepted), "Not started: kobe has not accepted this iPad"),
            (.refused(.badProof), "Not started: kobe has not accepted this iPad"),
            (.refused(.perriOff), "Not started: Perri from devices is off on kobe"),
            (.refused(.perriUnavailable), "Not started: Perri is not set up on kobe"),
            (.refused(.rateLimited), "Not started: Too many actions, wait a moment"),
            (.refused(.expired), "Not started: Expired, try again"),
            (.refused(.revoked), "Not started: Revoked on this device"),
            (.refused(.notAct), "Not started: Revoked on this device"),
            (.refused(.egressMetadata), "Not started: Details stay on kobe"),
            (.refused(.clockSkew), "Not started: " + ActCopy.clockOff(host: "kobe")),
            (.refused(.focusClosed), "Not started: " + ActCopy.staysOnHost("kobe")),
            (.refused(.malformed), undelivered),
            (.refused(.sessionEnded), undelivered),
            (.refused(.notAnswerable), undelivered),
            (.refused(.unknown), undelivered),
            (.refused(nil), undelivered),
            (.noAnswer, "Not started: no answer from kobe"),
            (.notSent, "Not started: No connection"),
            (.refused(.mayHaveReached), "It may have reached kobe. Check there before starting again."),
        ]
        for (phase, expected) in cases {
            let words = ActCopy.perriStartFailure(phase, host: "kobe", device: "iPad")
            XCTAssertEqual(words, expected, "\(phase)")
            XCTAssertFalse(words?.contains("_") ?? true, "no wire code reaches the screen: \(words ?? "nil")")
            assertCard(input(projection(), device: "iPad", attempt: phase),
                       [status("Perri on kobe · 27 PRs waiting"), notStarted(expected)], enabled, "\(phase)")
        }
    }

    func testAnAttemptThatHasNotFailedHasNoFailureWords() {
        let phases: [Phase] = [.authenticating, .sending, .started(runId: "run-1", atMs: at205)]
        for phase in phases {
            XCTAssertNil(ActCopy.perriStartFailure(phase, host: "kobe", device: "iPhone"), "\(phase)")
        }
    }
}
