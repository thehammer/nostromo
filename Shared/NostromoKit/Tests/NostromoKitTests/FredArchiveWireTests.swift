// NostromoKit — FredArchiveWireTests.swift
//
// Decodes the Fred archive golden (`tests/fixtures/fred/fred-archive-frames.json`) and the unknown-word fallbacks.

import XCTest
@testable import NostromoKit

final class FredArchiveWireTests: XCTestCase {

    private func fixture(_ name: String) throws -> Data {
        var root = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { root.deleteLastPathComponent() }
        return try Data(contentsOf: root.appendingPathComponent("tests/fixtures/fred/\(name)"))
    }

    private func frames(_ key: String) throws -> [Data] {
        let data = try fixture("fred-archive-frames.json")
        let root = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        let arr = try XCTUnwrap(root[key] as? [[String: Any]])
        return try arr.map { try JSONSerialization.data(withJSONObject: $0) }
    }

    private func decode<T: Decodable>(_ type: T.Type, _ json: String) throws -> T {
        try JSONDecoder().decode(type, from: Data(json.utf8))
    }

    func testEveryServerResultDecodesWithItsOpOutcomeReasonAndMessageId() throws {
        let results = try frames("server").map { try JSONDecoder().decode(FredArchiveResult.self, from: $0) }

        XCTAssertEqual(results.map(\.requestId),
                       ["req-archive-1", "req-undo-1"]
                       + (1...13).map { "req-refused-\($0)" }
                       + ["req-invalid-1"])
        XCTAssertEqual(results.map(\.op),
                       [.archive, .undo,
                        .archive, .archive, .archive, .archive, .undo, .archive,
                        .archive, .archive, .archive, .archive, .archive, .undo, .archive,
                        .archive])
        XCTAssertEqual(results.map(\.ok), [true, true] + Array(repeating: false, count: 14))
        XCTAssertEqual(results.map(\.reason),
                       [nil, nil,
                        .notOperatorApp, .invalidRequest, .notInInbox, .notMicrosoft, .undoNotAllowed,
                        .needsPermission, .alreadyGone, .throttled, .serverError, .network,
                        .signInExpired, .inArchiveFolder, .unconfirmed,
                        .invalidRequest])
        XCTAssertEqual(results.map(\.messageId),
                       ["AAMk-FAKE-0001", "work:AAMk-FAKE-0002"]
                       + Array(repeating: "AAMk-FAKE-0003", count: 13)
                       + [nil])
    }

    func testEveryServerResultFrameArrivesAsAFredArchiveResultMessage() throws {
        let serverFrames = try frames("server")
        XCTAssertFalse(serverFrames.isEmpty)

        for frame in serverFrames {
            let expected = try JSONDecoder().decode(FredArchiveResult.self, from: frame)
            guard case .fredArchiveResult(let result) = ServerMsg.decode(from: frame) else {
                XCTFail("\(expected.requestId) did not decode as fredArchiveResult")
                continue
            }
            XCTAssertEqual(result, expected)
        }
    }

    func testUnrecognisedWordsFallBackToUnknown() throws {
        let r = try decode(FredArchiveResult.self,
                           #"{"request_id":"x","op":"shred","ok":false,"reason":"from_the_future"}"#)
        XCTAssertEqual(r.op, .unknown)
        XCTAssertEqual(r.reason, .unknown)

        let row = try decode(FredArchiveRow.self, #"{"message_id":"m","state":"teleporting"}"#)
        XCTAssertEqual(row.state, .unknown)
    }

    func testAbsentFieldsNeverReadAsSuccess() throws {
        let r = try decode(FredArchiveResult.self, #"{"request_id":"x"}"#)
        XCTAssertEqual(r.op, .unknown)
        XCTAssertFalse(r.ok)
        XCTAssertEqual(r.reason, .unknown)
        XCTAssertNil(r.messageId)

        XCTAssertEqual(try decode(FredArchiveRow.self, #"{"message_id":"m"}"#).state, .unknown)
    }

    func testASuccessCarriesNoReason() throws {
        let r = try decode(FredArchiveResult.self,
                           #"{"request_id":"x","op":"archive","ok":true,"reason":"network"}"#)
        XCTAssertTrue(r.ok)
        XCTAssertNil(r.reason)
    }

    func testEveryStateFrameDecodesItsArchiveRowsOrNoneWhenTheKeyIsAbsent() throws {
        let states = try frames("state").map { try JSONDecoder().decode(FredStateArchive.self, from: $0) }
        XCTAssertEqual(states.count, 2)

        XCTAssertEqual(states[0].archive.map(\.messageId),
                       ["AAMk-FAKE-0001", "work:AAMk-FAKE-0002", "AAMk-FAKE-0004"])
        XCTAssertEqual(states[0].archive.map(\.state), [.pending, .archived, .movingBack])
        XCTAssertTrue(states[1].archive.isEmpty)
    }

    func testAMalformedRowIsSkippedWithoutLosingTheOthers() throws {
        let s = try decode(FredStateArchive.self, #"""
            {"type":"fred_state","archive":[
                {"message_id":"a","state":"pending"},
                {"state":"archived"},
                "not a row",
                {"message_id":"b","state":"archived"}
            ]}
            """#)
        XCTAssertEqual(s.archive.map(\.messageId), ["a", "b"])
        XCTAssertEqual(s.archive.map(\.state), [.pending, .archived])
    }
}
