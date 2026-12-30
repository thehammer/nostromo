// NostromoKit — PerriFeedbackTests.swift
//
// "A haptic only for the outcome of a start this phone had in flight, and only once." What these guard
// (`PerriFeedback`):
//   * an attempt that was in flight (Face ID up, or sending) and is now started earns .runStarted;
//     refused, not sent or unanswered earns .notStarted, which wins when both happen at once;
//   * nothing else earns one: a re-render, Face ID cancelled, a late answer after "no answer", an
//     attempt seen for the first time, or another tap's attempt.

import XCTest
@testable import NostromoKit

final class PerriFeedbackTests: XCTestCase {

    private typealias Phase = PerriStartAttempt.Phase

    private let started = PerriStartAttempt.Phase.started(runId: "run-1", atMs: 1_795_000_001_000)

    private func snapshot(_ attempts: [(id: String, phase: Phase)]) -> PerriFeedback.Snapshot {
        PerriFeedback.Snapshot(attempts: attempts.map { PerriStartAttempt(id: $0.id, phase: $0.phase) })
    }

    private func one(_ phase: Phase, id: String = "tap-1") -> PerriFeedback.Snapshot {
        snapshot([(id: id, phase: phase)])
    }

    private var empty: PerriFeedback.Snapshot { snapshot([]) }

    private func event(_ old: PerriFeedback.Snapshot, _ new: PerriFeedback.Snapshot) -> PerriFeedback.Event? {
        PerriFeedback.event(from: old, to: new)
    }

    private var inFlight: [Phase] { [.authenticating, .sending] }
    private var failures: [Phase] {
        [.refused(.rateLimited), .refused(.mayHaveReached), .refused(nil), .notSent, .noAnswer]
    }

    func testAStartInFlightThatStartsIsFelt() {
        for old in inFlight {
            XCTAssertEqual(event(one(old), one(started)), .runStarted, "from \(old)")
        }
    }

    func testAStartInFlightThatDoesNotHappenIsFelt() {
        for old in inFlight {
            for new in failures {
                XCTAssertEqual(event(one(old), one(new)), .notStarted, "\(old) to \(new)")
            }
        }
    }

    func testTheSameSnapshotAgainIsSilent() {
        for phase in inFlight + failures + [started] {
            XCTAssertNil(event(one(phase), one(phase)), "\(phase)")
        }
        XCTAssertNil(event(empty, empty))
    }

    func testFaceIDPassingOrBeingCancelledIsSilent() {
        XCTAssertNil(event(empty, one(.authenticating)), "the tap")
        XCTAssertNil(event(one(.authenticating), one(.sending)), "passed")
        XCTAssertNil(event(one(.authenticating), empty), "cancelled, with no earlier attempt")
        XCTAssertNil(event(one(.authenticating, id: "tap-2"), one(.notSent, id: "tap-1")),
                     "cancelled, the earlier attempt back")
    }

    func testAnOutcomeThatWasNotInFlightIsSilent() {
        let cases: [(Phase, Phase)] = [
            (.noAnswer, started),
            (.notSent, started),
            (.refused(.expired), started),
            (.noAnswer, .refused(.expired)),
            (.notSent, .refused(.expired)),
        ]
        for (old, new) in cases {
            XCTAssertNil(event(one(old), one(new)), "\(old) to \(new)")
        }
    }

    func testAnAttemptSeenForTheFirstTimeIsSilent() {
        for phase in failures + [started] {
            XCTAssertNil(event(empty, one(phase)), "\(phase)")
        }
    }

    func testAnotherTapsOutcomeIsNotThisOnes() {
        XCTAssertNil(event(one(.sending, id: "tap-1"), one(started, id: "tap-2")))
        XCTAssertNil(event(one(.sending, id: "tap-1"), one(.noAnswer, id: "tap-2")))
    }

    func testNotStartedWinsWhenTwoMacsAnswerAtOnce() {
        let old = snapshot([(id: "a", phase: .sending), (id: "b", phase: .sending)])

        XCTAssertEqual(event(old, snapshot([(id: "a", phase: started), (id: "b", phase: .noAnswer)])), .notStarted)
        XCTAssertEqual(event(old, snapshot([(id: "b", phase: .noAnswer), (id: "a", phase: started)])), .notStarted,
                       "whatever the order")
        XCTAssertEqual(event(old, snapshot([(id: "a", phase: started), (id: "b", phase: started)])), .runStarted)
    }

    func testOneMacStartingIsFeltWhileAnotherIsStillBeingSent() {
        let old = snapshot([(id: "a", phase: .sending), (id: "b", phase: .sending)])
        let new = snapshot([(id: "a", phase: started), (id: "b", phase: .sending)])

        XCTAssertEqual(event(old, new), .runStarted)
    }
}

// MARK: - Decisions

/// "A haptic for a decision this phone could post the first time it is seen, and for the outcome of this
/// phone's own answer, once." Nothing for anyone else's answer, a cancel, a replay or a reconnect.
final class PerriDecisionFeedbackTests: XCTestCase {

    private typealias Phase = PerriAnswerAttempt.Phase

    private let host = "mac-b"

    private func attempt(_ phase: Phase, answer: PerriDecideAnswer = .approve,
                         tap: String = "tap-1") -> PerriAnswerAttempt {
        PerriAnswerAttempt(id: tap, answer: answer, nonce: PerriAnswerFixture.nonce, phase: phase)
    }

    private func card(_ id: String = "d1", state: String = "open", nonce: String = PerriAnswerFixture.nonce,
                      by: String? = nil, attempt: PerriAnswerAttempt? = nil, isAway: Bool = false,
                      holdsAct: Bool = true, leaveOnly: Bool = false) throws -> PerriDecisionCardModel {
        let decoded = try PerriAnswerFixture.card {
            PerriAnswerFixture.plainApprove(&$0)
            $0["id"] = id
            $0["state"] = state
            $0["nonce"] = nonce
            if leaveOnly { $0["answers"] = ["leave"] }
            if let by {
                $0["answered"] = ["by": ["kind": by, "name": by == "device" ? PerriAnswerFixture.device : "mac-b"],
                                  "answer": "approve", "at_ms": 1_795_000_090_000] as [String: Any]
            }
        }
        var input = PerriAnswerFixture.input(decoded, attempt: attempt)
        input.isAway = isAway
        input.holdsAct = holdsAct
        return PerriDecisionCardModel(input)
    }

    /// A memory whose baseline for `host` is `cards`.
    private func memory(_ cards: [PerriDecisionCardModel] = []) -> PerriFeedback.DecisionMemory {
        var memory = PerriFeedback.DecisionMemory()
        let first = memory.event(host: host, cards: cards, appActive: true)
        XCTAssertNil(first, "the baseline is silent")
        return memory
    }

    private func feed(_ memory: inout PerriFeedback.DecisionMemory, _ cards: [PerriDecisionCardModel],
                      active: Bool = true) -> PerriFeedback.DecisionEvent? {
        memory.event(host: host, cards: cards, appActive: active)
    }

    func testANewDecisionThisPhoneCanPostIsFeltOnceForEver() throws {
        var m = memory()

        XCTAssertEqual(feed(&m, [try card()]), .decisionReady)

        XCTAssertNil(feed(&m, [try card()]), "a re-render")
        XCTAssertNil(feed(&m, [try card(nonce: PerriAnswerFixture.otherNonce)]), "a re-offer")
        XCTAssertNil(feed(&m, []))
        XCTAssertNil(feed(&m, [try card()]), "a replay")
        XCTAssertNil(feed(&m, [try card(isAway: true)]))
        XCTAssertNil(feed(&m, [try card()]), "a reconnect")
    }

    func testWhatIsThereWhenTheAppFirstLooksIsSilent() throws {
        var m = memory([try card()])

        XCTAssertNil(feed(&m, [try card()]))
        XCTAssertEqual(feed(&m, [try card(), try card("d2")]), .decisionReady)
    }

    func testEachMacHasItsOwnBaseline() throws {
        var m = memory()

        let baseline = m.event(host: "air", cards: [try card("a1")], appActive: true)
        XCTAssertNil(baseline)
        let next = m.event(host: "air", cards: [try card("a1"), try card("a2")], appActive: true)
        XCTAssertEqual(next, .decisionReady)
    }

    func testADecisionThisPhoneCannotPostIsSilentUntilItCan() throws {
        var m = memory()

        XCTAssertNil(feed(&m, [try card(holdsAct: false)]))
        XCTAssertNil(feed(&m, [try card("d2", leaveOnly: true)]))
        XCTAssertEqual(feed(&m, [try card()]), .decisionReady)
    }

    func testADecisionSeenWhileTheAppIsNotActiveIsSeenSilently() throws {
        var m = memory()

        XCTAssertNil(feed(&m, [try card()], active: false))
        XCTAssertNil(feed(&m, [try card()]))
    }

    func testThisPhonesAnswerThatIsPostedIsFeltOnce() throws {
        for pending in [Phase.sending, .accepted] {
            var m = memory([try card()])
            XCTAssertNil(feed(&m, [try card(attempt: attempt(pending))]))

            let posted = try card(state: "posted", by: "device", attempt: attempt(.accepted))
            XCTAssertEqual(feed(&m, [posted]), .posted, "from \(pending)")
            XCTAssertNil(feed(&m, [posted]))
        }
    }

    func testAnAcceptedLeaveIsFeltOnce() throws {
        var m = memory([try card()])
        XCTAssertNil(feed(&m, [try card(attempt: attempt(.sending, answer: .leave))]))

        let left = try card(state: "left", by: "device", attempt: attempt(.accepted, answer: .leave))
        XCTAssertEqual(feed(&m, [left]), .left)
        XCTAssertNil(feed(&m, [left]))
    }

    func testAnAnswerThatDidNotHappenIsFeltOnce() throws {
        let failures: [Phase] = [.refused(.rateLimited), .refused(.mayHaveReached), .refused(nil), .expired,
                                 .answeredElsewhere(by: "mac-b", answer: .leave)]
        for failure in failures {
            var m = memory([try card()])
            XCTAssertNil(feed(&m, [try card(attempt: attempt(.sending))]))

            XCTAssertEqual(feed(&m, [try card(attempt: attempt(failure))]), .notDone, "\(failure)")
            XCTAssertNil(feed(&m, [try card(attempt: attempt(failure))]), "\(failure)")
        }
    }

    func testAnAcceptedAnswerThatIsNotPostedIsFeltAsNotDone() throws {
        let outcomes: [(String, PerriDecisionCardModel)] = [
            ("not posted", try card(state: "not_posted", by: "device", attempt: attempt(.accepted))),
            ("stale", try card(state: "stale", attempt: attempt(.accepted))),
            ("offered again", try card(nonce: PerriAnswerFixture.otherNonce, attempt: attempt(.accepted))),
        ]
        for (name, outcome) in outcomes {
            var m = memory([try card()])
            XCTAssertNil(feed(&m, [try card(attempt: attempt(.accepted))]))

            XCTAssertEqual(feed(&m, [outcome]), .notDone, name)
            XCTAssertNil(feed(&m, [outcome]), name)
        }
    }

    func testTheOutcomeIsFeltEvenInTheFirstCallAfterTheBaseline() throws {
        var m = memory([try card(attempt: attempt(.sending))])

        XCTAssertEqual(feed(&m, [try card(state: "posted", by: "device", attempt: attempt(.accepted))]), .posted)
    }

    func testACancelledFaceIDAnotherDevicesAnswerAndAnAutoPostAreSilent() throws {
        var cancelled = memory([try card()])
        XCTAssertNil(feed(&cancelled, [try card(attempt: attempt(.authenticating))]))
        XCTAssertNil(feed(&cancelled, [try card()]))

        for by in ["device", "mac", "auto"] {
            var m = memory([try card()])
            XCTAssertNil(feed(&m, [try card(state: "posting", by: by)]), by)
            XCTAssertNil(feed(&m, [try card(state: "posted", by: by)]), by)
        }
    }

    func testNotDoneBeatsPostedBeatsLeftBeatsReady() throws {
        let failed = try card("fail", attempt: attempt(.expired, tap: "tap-fail"))
        let posted = try card("post", state: "posted", by: "device", attempt: attempt(.accepted, tap: "tap-post"))
        let left = try card("left", state: "left", by: "device", attempt: attempt(.accepted, answer: .leave, tap: "tap-left"))
        let ready = try card("new")
        let before = [try card("fail"), try card("post"), try card("left")]
        let sending = [try card("fail", attempt: attempt(.sending, tap: "tap-fail")),
                       try card("post", attempt: attempt(.sending, tap: "tap-post")),
                       try card("left", attempt: attempt(.sending, answer: .leave, tap: "tap-left"))]
        func waiting() -> PerriFeedback.DecisionMemory {
            var m = memory(before)
            XCTAssertNil(feed(&m, sending))
            return m
        }

        var all = waiting()
        XCTAssertEqual(feed(&all, [ready, left, posted, failed]), .notDone)
        var noFailure = waiting()
        XCTAssertEqual(feed(&noFailure, [ready, left, posted]), .posted)
        var onlyLeft = waiting()
        XCTAssertEqual(feed(&onlyLeft, [ready, left]), .left)
    }
}
