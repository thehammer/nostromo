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
