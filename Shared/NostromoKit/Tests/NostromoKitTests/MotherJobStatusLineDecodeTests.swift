// NostromoKit — MotherJobStatusLineDecodeTests.swift
//
// `status_line` on a Mother job is read tolerantly: the wire may omit it, send null, or send the wrong
// type. `status_facts` is Mother's whole status OBJECT (its `text` is the status line), so it is not
// decoded: whatever shape it has, it never costs the job (iOS decodes the whole `mother_jobs` frame
// all-or-nothing). Fixtures below are copied from the shapes lib/status_line.sh emits.

import XCTest
@testable import NostromoKit

final class MotherJobStatusLineDecodeTests: XCTestCase {

    private func decode(extra: String = "") throws -> MotherJob {
        let json = """
        {"id": "j1", "state": "running", "title": "T"\(extra.isEmpty ? "" : ", " + extra)}
        """
        return try JSONDecoder().decode(MotherJob.self, from: Data(json.utf8))
    }

    /// Mutation: map `statusLine` to the wrong key (or stop decoding it) -> fails.
    func testStatusLineIsReadWhenPresent() throws {
        let job = try decode(extra: #""status_line": "Running the gates""#)
        XCTAssertEqual(job.statusLine, "Running the gates")
    }

    /// Mutation: make an absent key throw or default to "" instead of nil -> fails.
    func testStatusLineIsNilWhenAbsent() throws {
        let job = try decode()
        XCTAssertNil(job.statusLine)
    }

    /// Mutation: replace `try?` with `try` on status_line -> a null throws and the job is lost.
    func testNullStatusLineIsNilAndTheJobStillDecodes() throws {
        let job = try decode(extra: #""status_line": null"#)
        XCTAssertNil(job.statusLine)
        XCTAssertEqual(job.id, "j1")
        XCTAssertEqual(job.state, "running")
    }

    /// Mutation: replace `try?` with `try` on status_line -> a type mismatch throws and the job is lost.
    func testNumericStatusLineIsNilAndTheJobStillDecodes() throws {
        let job = try decode(extra: #""status_line": 42"#)
        XCTAssertNil(job.statusLine)
        XCTAssertEqual(job.id, "j1")
        XCTAssertEqual(job.title, "T")
    }

    // Real shapes (mother_job_status_json): status_facts is the object, status_line its `text`.
    private let heldFacts = #"{"phase":"held","reason":"gate_hold","since":"2026-11-28T14:02:11Z","text":"held: gate hold: blocking gates still red since 14:02 UTC","supervisor_pid":null,"gate":null,"outlived_s":null,"state":"awaiting"}"#
    private let gatingFacts = #"{"phase":"running","reason":"gates_running","since":null,"text":"running: gate lint (2/4), attempt 1/3, 5 min","supervisor_pid":4242,"gate":{"name":"lint","index":2,"total":4,"attempt":1,"max_attempts":3,"started_at":"2026-11-28T14:00:00Z"},"outlived_s":null,"state":"running"}"#
    private let queuedFacts = #"{"phase":"waiting","reason":"next","since":null,"text":"waiting: next to start","supervisor_pid":null,"gate":null,"outlived_s":null,"state":"queued"}"#

    /// Mutation: map statusLine to the wrong key, or let the object-valued status_facts throw -> fails.
    func testRealMotherStatusObjectsDecodeAndTheLineIsKept() throws {
        let cases: [(facts: String, line: String)] = [
            (heldFacts, "held: gate hold: blocking gates still red since 14:02 UTC"),
            (gatingFacts, "running: gate lint (2/4), attempt 1/3, 5 min"),
            (queuedFacts, "waiting: next to start"),
        ]
        for c in cases {
            let job = try decode(extra: "\"status_line\": \"\(c.line)\", \"status_facts\": \(c.facts)")
            XCTAssertEqual(job.statusLine, c.line)
            XCTAssertEqual(job.id, "j1")
        }
    }

    /// Mutation: decode status_facts strictly (non-try) -> an odd shape loses the job.
    func testStatusFactsAloneOrOfAnyShapeNeverCostTheJob() throws {
        for value in [heldFacts, gatingFacts, queuedFacts, "null", "\"just a string\"", "7", "[\"a\", 5, {}]",
                      #"{"phase": 3, "text": {"x": 1}, "gate": "no"}"#, "{}"] {
            let job = try decode(extra: "\"status_facts\": \(value)")
            XCTAssertNil(job.statusLine, "status_facts: \(value)")
            XCTAssertEqual(job.id, "j1")
            XCTAssertEqual(job.state, "running")
        }
    }

    /// Mutation: forget to encode statusLine (or encode under a different key) -> the
    /// round trip loses them.
    func testStatusLineSurvivesAnEncodeDecodeRoundTrip() throws {
        let job = MotherJob(id: "j2", state: "running", title: "T",
                            statusLine: "Waiting on review")
        let back = try JSONDecoder().decode(MotherJob.self, from: try JSONEncoder().encode(job))
        XCTAssertEqual(back.statusLine, "Waiting on review")
        XCTAssertEqual(back, job)
    }

    /// Mutation: encode nil/empty as a non-nil value -> a job without them gains them on round trip.
    func testAJobWithoutStatusRoundTripsWithoutStatus() throws {
        let job = MotherJob(id: "j3", state: "queued", title: "T")
        let back = try JSONDecoder().decode(MotherJob.self, from: try JSONEncoder().encode(job))
        XCTAssertNil(back.statusLine)
        XCTAssertEqual(back, job)
    }
}
