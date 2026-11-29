// NostromoKit — MotherJobStatusLineDecodeTests.swift
//
// `status_line` and `status_facts` on a Mother job are read tolerantly: the wire may omit them, send
// null, or send something richer than strings later. None of that may ever cost the job (iOS decodes
// the whole `mother_jobs` frame all-or-nothing).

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
        XCTAssertEqual(job.statusFacts, [])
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

    /// Mutation: drop the status_facts key mapping -> facts come back empty.
    func testStatusFactsOfStringsAreKept() throws {
        let job = try decode(extra: #""status_facts": ["3 gates passed", "review pending"]"#)
        XCTAssertEqual(job.statusFacts, ["3 gates passed", "review pending"])
    }

    /// Mutation: decode facts as `[String]` strictly (one bad element loses all) or keep non-strings
    /// (e.g. stringify them) -> fails.
    func testMixedStatusFactsKeepOnlyTheStringsInOrder() throws {
        let job = try decode(extra: #""status_facts": ["first", 5, {}, "second", null, ["x"]]"#)
        XCTAssertEqual(job.statusFacts, ["first", "second"])
        XCTAssertEqual(job.id, "j1", "A richer fact never costs the job")
    }

    /// Mutation: default status_facts to nil-then-crash or non-empty -> fails.
    func testAbsentStatusFactsAreEmpty() throws {
        XCTAssertEqual(try decode().statusFacts, [])
    }

    /// Mutation: replace `try?` with `try` on status_facts -> a non-array throws and the job is lost.
    func testNonArrayOrNullStatusFactsAreEmptyAndTheJobStillDecodes() throws {
        for value in ["null", "\"just a string\"", "7", "{\"a\": 1}"] {
            let job = try decode(extra: "\"status_facts\": \(value)")
            XCTAssertEqual(job.statusFacts, [], "status_facts: \(value)")
            XCTAssertEqual(job.id, "j1")
        }
    }

    /// Mutation: forget to encode statusLine / statusFacts (or encode under a different key) -> the
    /// round trip loses them.
    func testStatusLineAndFactsSurviveAnEncodeDecodeRoundTrip() throws {
        let job = MotherJob(id: "j2", state: "running", title: "T",
                            statusLine: "Waiting on review", statusFacts: ["a", "b"])
        let back = try JSONDecoder().decode(MotherJob.self, from: try JSONEncoder().encode(job))
        XCTAssertEqual(back.statusLine, "Waiting on review")
        XCTAssertEqual(back.statusFacts, ["a", "b"])
        XCTAssertEqual(back, job)
    }

    /// Mutation: encode nil/empty as a non-nil value -> a job without them gains them on round trip.
    func testAJobWithoutStatusRoundTripsWithoutStatus() throws {
        let job = MotherJob(id: "j3", state: "queued", title: "T")
        let back = try JSONDecoder().decode(MotherJob.self, from: try JSONEncoder().encode(job))
        XCTAssertNil(back.statusLine)
        XCTAssertEqual(back.statusFacts, [])
        XCTAssertEqual(back, job)
    }
}
