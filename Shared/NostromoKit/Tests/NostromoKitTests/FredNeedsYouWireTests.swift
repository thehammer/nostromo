// NostromoKit — FredNeedsYouWireTests.swift
//
// Decodes the daemon's golden fixtures (`tests/fixtures/fred/`) and an old-shape frame.

import XCTest
@testable import NostromoKit

final class FredNeedsYouWireTests: XCTestCase {

    private func fixture(_ name: String) throws -> Data {
        var root = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { root.deleteLastPathComponent() }
        return try Data(contentsOf: root.appendingPathComponent("tests/fixtures/fred/\(name)"))
    }

    func testNeedsYouFrameDecodesRowsInOrderWithSources() throws {
        let msg = ServerMsg.decode(from: try fixture("fred-state-needs-you.json"))
        guard case .fredState(_, let calendar, let needsYou, let sources) = msg else {
            return XCTFail("expected .fredState, got \(msg)")
        }
        let n = try XCTUnwrap(needsYou)
        XCTAssertEqual(n.rows.map(\.id), ["meeting:e1", "mail:m1", "invite:e2", "mail:m2"])
        XCTAssertEqual(n.rows.map(\.kind), [.meetingSoon, .vipMail, .invite, .unreadMail])
        XCTAssertEqual(n.rows[0].joinUrl, "https://meet.example.test/join/abc")
        XCTAssertEqual(n.count, 4)
        XCTAssertEqual(n.summary, .hasItems)
        XCTAssertEqual(sources?.map(\.source), [.mail, .calendar])
        XCTAssertEqual(sources?.map(\.state), [.checked, .checked])
        XCTAssertEqual(calendar.pendingInvites.count, 1)
        XCTAssertFalse(calendar.pendingInvites[0].isOrganizer)
    }

    func testEverySourceStateFixtureDecodesToAKnownCase() throws {
        let all = try JSONDecoder.nostromo.decode([FredSourceStatus].self, from: try fixture("fred-source-states.json"))
        XCTAssertEqual(all.count, 16)
        XCTAssertFalse(all.contains { $0.state == .unknown || $0.source == .unknown })
        XCTAssertEqual(Set(all.map(\.state)), Set(FredSourceState.allCases).subtracting([.unknown]))
        let stale = try XCTUnwrap(all.first { $0.source == .mail && $0.state == .stale })
        XCTAssertEqual(stale.failingAccounts, ["work"])
        XCTAssertNotNil(stale.checkedAt)
        let calendarStale = try XCTUnwrap(all.first { $0.source == .calendar && $0.state == .stale })
        XCTAssertNil(calendarStale.checkedAt)
        let limited = try XCTUnwrap(all.first { $0.state == .rateLimited })
        XCTAssertNotNil(limited.retryAt)
    }

    func testOldShapeFrameDecodesWithoutNeedsYou() {
        let json = #"{"type":"fred_state","mailbox":{"unread_count":0,"items":[],"stale":false},"calendar":{"events":[],"sweater":"sage","stale":false}}"#
        guard case .fredState(_, let calendar, let needsYou, let sources) = ServerMsg.decode(from: Data(json.utf8)) else {
            return XCTFail("expected .fredState")
        }
        XCTAssertNil(needsYou)
        XCTAssertNil(sources)
        XCTAssertTrue(calendar.pendingInvites.isEmpty)
    }

    func testUnknownWordsNeverFailTheFrame() {
        let json = #"""
        {"type":"fred_state","mailbox":{"unread_count":0,"items":[],"stale":false},
         "calendar":{"events":[],"sweater":"sage","stale":false},
         "needs_you":{"rows":[{"id":"x","source":"teams","kind":"carrier_pigeon","title":"t","dimmed":false}],
                      "count":1,"summary":"mystery"},
         "sources":[{"source":"teams","state":"on_fire","has_data":false}]}
        """#
        guard case .fredState(_, _, let needsYou, let sources) = ServerMsg.decode(from: Data(json.utf8)) else {
            return XCTFail("an unknown word must not fail the frame")
        }
        XCTAssertEqual(needsYou?.rows.first?.source, .unknown)
        XCTAssertEqual(needsYou?.rows.first?.kind, .unknown)
        XCTAssertEqual(needsYou?.summary, .unknown)
        XCTAssertEqual(sources?.first?.state, .unknown)
    }
}
