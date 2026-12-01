// NostromoKit — MotherLimiterWaitCodeTests.swift
//
// Mother's `limiter.wait` object on a job record names why the job waits with a `code`. Two codes are newer
// than the vendored limiter fixture: `supervisor_wait` (a supervisor still holds the job) and `drained` (the
// queue is draining). The app has no code-to-label mapping and must not grow one by accident: `code` is
// carried as an opaque string, and the words the operator reads are Mother's own `reason`. So a code this
// build has never seen decodes, never throws, and its reason is what `waitText` shows.

import XCTest
@testable import NostromoKit

final class MotherLimiterWaitCodeTests: XCTestCase {

    private func wait(code: String, reason: String, advisory: Bool = false) throws -> MotherLimiter.Waiting {
        let object: [String: Any] = [
            "code": code, "reason": reason, "source": "supervisor", "advisory": advisory,
            "since": "2026-11-28T14:02:11Z",
        ]
        return try XCTUnwrap(MotherLimiter.decodeWait(object), "\(code) did not decode")
    }

    func testTheSupervisorWaitCodeDecodesWithEveryField() throws {
        let w = try wait(code: "supervisor_wait", reason: "supervisor still running, 14 min")
        XCTAssertEqual(w.code, "supervisor_wait")
        XCTAssertEqual(w.reason, "supervisor still running, 14 min")
        XCTAssertEqual(w.source, "supervisor")
        XCTAssertFalse(w.advisory)
        XCTAssertEqual(w.since, "2026-11-28T14:02:11Z")
        XCTAssertNil(w.would)
    }

    func testTheDrainedCodeDecodesWithEveryField() throws {
        let w = try wait(code: "drained", reason: "queue is draining, nothing new starts", advisory: true)
        XCTAssertEqual(w.code, "drained")
        XCTAssertEqual(w.reason, "queue is draining, nothing new starts")
        XCTAssertEqual(w.source, "supervisor")
        XCTAssertTrue(w.advisory)
        XCTAssertEqual(w.since, "2026-11-28T14:02:11Z")
    }

    func testTheWaitingTextShowsMothersReasonNotAWordOfTheApps() throws {
        // There is no code-to-label mapping in the app: whatever the code, the text is `Waiting: <reason>`.
        for (code, reason) in [("supervisor_wait", "supervisor still running, 14 min"),
                               ("drained", "queue is draining, nothing new starts"),
                               ("a_code_from_the_future", "something Mother says in its own words")] {
            let w = try wait(code: code, reason: reason)
            XCTAssertEqual(MotherLimiterPresentation.waitText(w), "Waiting: \(reason)", code)
            XCTAssertFalse(MotherLimiterPresentation.waitText(w).contains(code), "the code is not shown: \(code)")
        }
    }

    func testAWaitWithNoReasonHasNothingToShowWhateverItsCode() {
        for code in ["supervisor_wait", "drained"] {
            XCTAssertNil(MotherLimiter.decodeWait(["code": code, "advisory": false]), code)
            XCTAssertNil(MotherLimiter.decodeWait(["code": code, "reason": ""]), code)
        }
    }

    func testAWaitWithoutACodeStillDecodesFromItsReason() throws {
        let w = try XCTUnwrap(MotherLimiter.decodeWait(["reason": "supervisor still running"]))
        XCTAssertEqual(w.code, "")
        XCTAssertEqual(MotherLimiterPresentation.waitText(w), "Waiting: supervisor still running")
    }

    func testTheWaitingTextFeedsALineTwoFactForAQueuedRowWithNoStatusLine() throws {
        // End to end through the row: the wait text is the fact when Mother sent no status line.
        let w = try wait(code: "supervisor_wait", reason: "supervisor still running")
        let m = MotherJobRowModel(id: "j", state: "queued", title: "t",
                                  waitText: MotherLimiterPresentation.waitText(w))
        XCTAssertEqual(MotherRowLineTwo.stateFact(for: m), "Waiting: supervisor still running")
    }
}
