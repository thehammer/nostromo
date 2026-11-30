// NostromoKit — MotherJobStatusLineGoldenTests.swift
//
// Mother's `status_line` as the daemon puts it on the wire, and as the phone's queue shows it.
//
// `tests/fixtures/mother-v2/mother-jobs-status-line.json` is the daemon's own `ServerMsg::MotherJobs`
// frame (written by `tests/mother_status_line.rs` with `UPDATE_GOLDEN=1`; its jobs are decoded from
// `mother list` JSON by the real decode path, so what is in the file is what the daemon sends). It holds:
//
//   sl-running      running, `running: gate swift-ci (attempt 1/2), 14 min`
//   sl-awaiting     awaiting (paused_reason user, no question), `held: cost cap since 14:02`
//   sl-null         queued, `status_line` was null on Mother's side, so the key is absent
//   sl-wrong-type   ready, `status_line` was a number on Mother's side, so the key is absent
//   sl-multiline    running, a multi-line line with control characters, already one clean line
//   sl-succeeded    succeeded, `succeeded`, with a PR url
//
// The contract: the Kit decodes every job (one with no line costs nothing), each job's `statusLine` is the
// golden's line or nil, and the phone's queue row shows that line as its second line.

import XCTest
@testable import NostromoKit

final class MotherJobStatusLineGoldenTests: XCTestCase {

    // MARK: - Fixture access

    /// `<repo>/tests/fixtures/mother-v2/mother-jobs-status-line.json`, found from this file's location
    /// (`<repo>/Shared/NostromoKit/Tests/NostromoKitTests/`), the same `#filePath` pattern
    /// `MotherJobAnnotationTests` uses.
    private static let goldenURL: URL = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()   // NostromoKitTests
        .deletingLastPathComponent()   // Tests
        .deletingLastPathComponent()   // NostromoKit
        .deletingLastPathComponent()   // Shared
        .deletingLastPathComponent()   // <repo>
        .appendingPathComponent("tests/fixtures/mother-v2/mother-jobs-status-line.json")

    private static let jobIds = [
        "sl-running", "sl-awaiting", "sl-null", "sl-wrong-type", "sl-multiline", "sl-succeeded",
    ]

    /// The line each golden job carries; nil is no line.
    private static let expectedLines: [String: String?] = [
        "sl-running": "running: gate swift-ci (attempt 1/2), 14 min",
        "sl-awaiting": "held: cost cap since 14:02",
        "sl-null": nil,
        "sl-wrong-type": nil,
        "sl-multiline": "running: gate a gate b gate c",
        "sl-succeeded": "succeeded",
    ]

    private func goldenData() throws -> Data {
        try Data(contentsOf: Self.goldenURL)
    }

    private func goldenJobObjects() throws -> [[String: Any]] {
        let root = try JSONSerialization.jsonObject(with: try goldenData())
        let frame = try XCTUnwrap(root as? [String: Any], "the golden is not a JSON object")
        XCTAssertEqual(frame["type"] as? String, "mother_jobs")
        return try XCTUnwrap(frame["jobs"] as? [[String: Any]], "the golden has no jobs array")
    }

    /// Every golden job decoded one by one, the way a job decodes on its own.
    private func goldenJobs() throws -> [MotherJob] {
        try goldenJobObjects().map {
            try JSONDecoder().decode(MotherJob.self, from: try JSONSerialization.data(withJSONObject: $0))
        }
    }

    private func job(_ id: String, file: StaticString = #filePath, line: UInt = #line) throws -> MotherJob {
        try XCTUnwrap(try goldenJobs().first { $0.id == id }, "\(id) is not in the golden", file: file, line: line)
    }

    /// The phone's queue rows for the golden jobs, built through the real merge.
    private func phoneRows() throws -> [MergedQueueRow] {
        MergedQueue.rows(primaryJobs: try goldenJobs(), primarySessions: [], hostedJobs: [:],
                         hostedSessions: [:], egress: [:], primaryName: "Sendai")
    }

    private func phoneRow(_ id: String, file: StaticString = #filePath, line: UInt = #line) throws -> MergedQueueRow {
        try XCTUnwrap(try phoneRows().first { $0.job?.id == id }, "no phone row for \(id)", file: file, line: line)
    }

    // MARK: - Decode

    func testGoldenHoldsEverySeededJob() throws {
        XCTAssertEqual(try goldenJobObjects().compactMap { $0["id"] as? String }, Self.jobIds)
    }

    func testEveryGoldenJobDecodesWithItsLineOrNone() throws {
        for id in Self.jobIds {
            let decoded = try job(id)
            XCTAssertEqual(decoded.statusLine, Self.expectedLines[id] ?? nil, id)
        }
    }

    func testTheWholeFrameDecodesAtOnceBecauseNoJobCostsTheFrame() throws {
        // iOS decodes the whole `jobs` array all-or-nothing: a job with no line, or one whose line the
        // daemon dropped as wrong-typed, must not stop the others.
        let jobs = try JSONDecoder().decode([MotherJob].self, from: try JSONSerialization.data(
            withJSONObject: try goldenJobObjects()))
        XCTAssertEqual(jobs.map(\.id), Self.jobIds)
    }

    func testTheOtherFieldsOfAJobWithoutALineAreIntact() throws {
        let queued = try job("sl-null")
        XCTAssertEqual(queued.state, "queued")
        XCTAssertEqual(queued.title, "title of sl-null")
        let ready = try job("sl-wrong-type")
        XCTAssertEqual(ready.state, "ready")
        XCTAssertEqual(ready.title, "title of sl-wrong-type")
        let done = try job("sl-succeeded")
        XCTAssertEqual(done.prUrl, "https://github.com/thehammer/nostromo/pull/7")
    }

    func testTheDaemonNeverSendsAMultiLineLine() throws {
        // The daemon puts one clean line on the wire: no line break, tab or control scalar.
        for object in try goldenJobObjects() {
            guard let line = object["status_line"] as? String else { continue }
            XCTAssertFalse(line.contains("\n") || line.contains("\r") || line.contains("\t"), line)
            XCTAssertFalse(line.unicodeScalars.contains { $0.properties.generalCategory == .control }, line)
        }
    }

    // MARK: - The phone's queue row

    func testThePhonesSecondLineIsTheJobsStatusLine() throws {
        for id in Self.jobIds {
            let row = try phoneRow(id)
            let presentation = QueueStateGroups.presentation(for: row)
            XCTAssertEqual(presentation.statusLine, Self.expectedLines[id] ?? nil, "\(id): the row's footnote")
        }
    }

    func testAJobWithNoLineHasNoInventedSecondLine() throws {
        for id in ["sl-null", "sl-wrong-type"] {
            let row = try phoneRow(id)
            XCTAssertNil(QueueStateGroups.presentation(for: row).statusLine, id)
        }
    }

    func testTheLineIsOnTheRowsInTheirStateGroupsToo() throws {
        let groups = QueueStateGroups.groups(from: try phoneRows())
        let lines = Dictionary(uniqueKeysWithValues: groups.flatMap { group in
            group.rows.compactMap { row in row.job.map { ($0.id, QueueStateGroups.presentation(for: row).statusLine) } }
        })
        XCTAssertEqual(lines.count, Self.jobIds.count)
        for id in Self.jobIds {
            XCTAssertEqual(lines[id] ?? nil, Self.expectedLines[id] ?? nil, id)
        }
    }

    func testAWorkHostsMetadataOnlyRowNeverShowsALine() throws {
        // A work host's job is a metadata-only row: no job is carried, so even if a line were present on the
        // wire it has nowhere to appear.
        let rows = MergedQueue.rows(primaryJobs: [], primarySessions: [], hostedJobs: ["kobe": try goldenJobs()],
                                    hostedSessions: [:], egress: ["kobe": .work], primaryName: "Sendai")
        XCTAssertEqual(rows.count, Self.jobIds.count)
        for row in rows {
            XCTAssertTrue(row.isMetadataOnly)
            let line = QueueStateGroups.presentation(for: row).statusLine
            for text in Self.expectedLines.values.compactMap({ $0 }) {
                XCTAssertFalse((line ?? "").contains(text), "\(row.id): \(line ?? "nil")")
            }
        }
    }
}
