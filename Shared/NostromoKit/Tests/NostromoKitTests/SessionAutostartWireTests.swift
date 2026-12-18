// NostromoKit — SessionAutostartWireTests.swift
//
// The daemon's `session_autostart_state` frame: waiting starts and each focus's last start attempt.
// Pinned against the shared golden frames in tests/fixtures/session_autostart/. Every word is a
// closed enum with `.unknown`, so a newer daemon's word never costs the frame.

import XCTest
@testable import NostromoKit

final class SessionAutostartWireTests: XCTestCase {

    // MARK: - Helpers

    /// `tests/fixtures/session_autostart/autostart-state.json`, found from this file's path
    /// (five levels up is the repository root).
    private func fixtureFrames(from filePath: String = #filePath) throws -> [SessionAutostartState] {
        var url = URL(fileURLWithPath: filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        url.appendPathComponent("tests/fixtures/session_autostart/autostart-state.json")
        let data = try Data(contentsOf: url)
        let frames = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [Any])
        return try frames.map {
            try JSONDecoder().decode(SessionAutostartState.self, from: JSONSerialization.data(withJSONObject: $0))
        }
    }

    private func decode(_ json: String) throws -> SessionAutostartState {
        try JSONDecoder().decode(SessionAutostartState.self, from: Data(json.utf8))
    }

    private func entryFrame(_ fields: String) -> String {
        #"{"type":"session_autostart_state","max":30,"stagger_secs":3,"entries":[{"tag":"t","eligible":true\#(fields)}]}"#
    }

    private func utc(_ s: String) -> Date { ISO8601DateFormatter().date(from: s)! }

    // MARK: - Fixture frames

    func testEveryFixtureFrameDecodesWithItsLimits() throws {
        let frames = try fixtureFrames()
        XCTAssertEqual(frames.count, 5)
        for f in frames {
            XCTAssertEqual(f.max, 30)
            XCTAssertEqual(f.staggerSecs, 3)
        }
    }

    func testFixtureFramesCarryEachWaitingReasonAndTheAbsentCase() throws {
        let frames = try fixtureFrames()
        XCTAssertEqual(frames[0].waiting, AutostartWaiting(count: 3, reason: .lowMemory))
        XCTAssertEqual(frames[1].waiting, AutostartWaiting(count: 2, reason: .limit))
        XCTAssertEqual(frames[2].waiting, AutostartWaiting(count: 5, reason: .staggering))
        XCTAssertEqual(frames[3].waiting, AutostartWaiting(count: 1, reason: .notReady))
        XCTAssertNil(frames[4].waiting)
    }

    func testStartedEntryCarriesItsDatesTriggerAndOutcome() throws {
        let e = try XCTUnwrap(try fixtureFrames()[0].entry(tag: "sample-started"))
        XCTAssertTrue(e.eligible)
        XCTAssertEqual(e.lastAttemptAt, utc("2026-12-10T14:00:00Z"))
        XCTAssertEqual(e.lastStartedAt, utc("2026-12-10T14:00:00Z"))
        XCTAssertEqual(e.lastTrigger, .boot)
        XCTAssertEqual(e.lastOutcome, .started)
        XCTAssertNil(e.held)
        XCTAssertEqual(e.failures, 0)
        XCTAssertNil(e.nextAttemptAfter)
    }

    func testFailedEntryCarriesFailuresAndNextAttempt() throws {
        let e = try XCTUnwrap(try fixtureFrames()[0].entry(tag: "sample-failed"))
        XCTAssertEqual(e.lastOutcome, .failed)
        XCTAssertEqual(e.failures, 1)
        XCTAssertEqual(e.nextAttemptAfter, utc("2026-12-10T14:07:00Z"))
        XCTAssertEqual(e.lastStartedAt, utc("2026-12-10T14:02:00Z"))
        XCTAssertEqual(e.lastTrigger, .notice)
    }

    func testHeldEntryCarriesTheHoldAlongsideItsOutcome() throws {
        let e = try XCTUnwrap(try fixtureFrames()[0].entry(tag: "sample-held"))
        XCTAssertEqual(e.held, .crashLoop)
        XCTAssertEqual(e.lastOutcome, .crashLoop)
        XCTAssertEqual(e.lastTrigger, .boot)
        XCTAssertEqual(e.failures, 3)
        XCTAssertEqual(e.nextAttemptAfter, utc("2026-12-10T14:24:00Z"))
    }

    func testOptedOutEntryIsNotEligible() throws {
        let e = try XCTUnwrap(try fixtureFrames()[0].entry(tag: "sample-opted-out"))
        XCTAssertFalse(e.eligible)
        XCTAssertEqual(e.lastOutcome, .optedOut)
    }

    func testNeverAttemptedEntryHasNoOutcomeTriggerDatesOrHold() throws {
        let e = try XCTUnwrap(try fixtureFrames()[0].entry(tag: "sample-never-attempted"))
        XCTAssertTrue(e.eligible)
        XCTAssertNil(e.lastOutcome)
        XCTAssertNil(e.lastTrigger)
        XCTAssertNil(e.lastAttemptAt)
        XCTAssertNil(e.lastStartedAt)
        XCTAssertNil(e.nextAttemptAfter)
        XCTAssertNil(e.held)
        XCTAssertNil(e.waiting)
        XCTAssertEqual(e.failures, 0)
    }

    func testAQueuedFocusCarriesItsOwnWaitingReason() throws {
        let frame = try fixtureFrames()[0]
        let memory = try XCTUnwrap(frame.entry(tag: "sample-waiting-low-memory"))
        XCTAssertEqual(memory.waiting, .lowMemory)
        XCTAssertNil(memory.lastOutcome, "never attempted, yet it says why it waits")
        XCTAssertEqual(try XCTUnwrap(frame.entry(tag: "sample-waiting-limit")).waiting, .limit)
        XCTAssertNil(try XCTUnwrap(frame.entry(tag: "sample-started")).waiting)
    }

    func testASweepStartCarriesTheSweepTrigger() throws {
        let e = try XCTUnwrap(try fixtureFrames()[0].entry(tag: "sample-swept"))
        XCTAssertEqual(e.lastTrigger, .sweep)
    }

    func testAnUnknownWaitingWordBecomesUnknown() throws {
        let s = try decode(entryFrame(#","waiting":"solar_flare""#))
        XCTAssertEqual(s.entries.first?.waiting, .unknown)
    }

    func testEntryLookupReturnsNilForAnUnknownTag() throws {
        XCTAssertNil(try fixtureFrames()[0].entry(tag: "no-such-focus"))
    }

    // MARK: - Vocabulary

    func testEveryOutcomeWordDecodesToItsCase() throws {
        let words: [(String, AutostartOutcome)] = [
            ("started", .started), ("already_running", .alreadyRunning),
            ("deferred_not_ready", .deferredNotReady), ("deferred_low_memory", .deferredLowMemory),
            ("floor", .floor), ("limit", .limit), ("crash_loop", .crashLoop), ("failed", .failed),
            ("not_eligible", .notEligible), ("opted_out", .optedOut), ("stopped_by_user", .stoppedByUser),
        ]
        for (word, expected) in words {
            let s = try decode(entryFrame(#","last_outcome":"\#(word)""#))
            XCTAssertEqual(s.entries.first?.lastOutcome, expected, word)
        }
    }

    func testTriggerWordsDecode() throws {
        XCTAssertEqual(try decode(entryFrame(#","last_trigger":"boot""#)).entries.first?.lastTrigger, .boot)
        XCTAssertEqual(try decode(entryFrame(#","last_trigger":"notice""#)).entries.first?.lastTrigger, .notice)
        XCTAssertEqual(try decode(entryFrame(#","last_trigger":"sweep""#)).entries.first?.lastTrigger, .sweep)
    }

    func testUnknownWordsBecomeUnknownWithoutCostingTheFrame() throws {
        let s = try decode(entryFrame(#","last_trigger":"cosmic_ray","last_outcome":"teleported","held":"mystery","failures":2"#))
        let e = try XCTUnwrap(s.entries.first)
        XCTAssertEqual(e.lastTrigger, .unknown)
        XCTAssertEqual(e.lastOutcome, .unknown)
        XCTAssertEqual(e.held, .unknown)
        XCTAssertEqual(e.failures, 2)
    }

    func testUnknownWaitingReasonBecomesUnknownAndKeepsTheCount() throws {
        let s = try decode(#"{"max":30,"stagger_secs":3,"waiting":{"count":4,"reason":"solar_flare"},"entries":[]}"#)
        XCTAssertEqual(s.waiting, AutostartWaiting(count: 4, reason: .unknown))
    }

    func testAFrameWithNoEntriesOrWaitingDecodes() throws {
        let s = try decode(#"{"max":10,"stagger_secs":1}"#)
        XCTAssertEqual(s.max, 10)
        XCTAssertNil(s.waiting)
        XCTAssertTrue(s.entries.isEmpty)
    }

    // MARK: - Timestamps

    func testFractionalSecondTimestampsParse() throws {
        let s = try decode(entryFrame(#","last_attempt_at":"2026-12-10T14:00:00.250Z","next_attempt_after":"2026-12-10T14:07:00.5Z""#))
        let e = try XCTUnwrap(s.entries.first)
        XCTAssertEqual(try XCTUnwrap(e.lastAttemptAt).timeIntervalSince1970,
                       utc("2026-12-10T14:00:00Z").timeIntervalSince1970 + 0.25, accuracy: 0.001)
        XCTAssertEqual(try XCTUnwrap(e.nextAttemptAfter).timeIntervalSince1970,
                       utc("2026-12-10T14:07:00Z").timeIntervalSince1970 + 0.5, accuracy: 0.001)
    }

    func testOffsetTimestampsParse() throws {
        let s = try decode(entryFrame(#","last_attempt_at":"2026-12-10T08:00:00-06:00""#))
        XCTAssertEqual(s.entries.first?.lastAttemptAt, utc("2026-12-10T14:00:00Z"))
    }
}
