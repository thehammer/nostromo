// NostromoKit — SlackWireTests.swift
//
// Decodes every Slack golden (`tests/fixtures/fred/slack-*.json`) and the unknown-word fallbacks.

import XCTest
@testable import NostromoKit

final class SlackWireTests: XCTestCase {

    private func fixture(_ name: String) throws -> Data {
        var root = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { root.deleteLastPathComponent() }
        return try Data(contentsOf: root.appendingPathComponent("tests/fixtures/fred/\(name)"))
    }

    private func frames(_ name: String) throws -> [Data] {
        let arr = try JSONSerialization.jsonObject(with: try fixture(name)) as! [[String: Any]]
        return try arr.map { try JSONSerialization.data(withJSONObject: $0) }
    }

    func testSignedInStateDecodesWorkspaceMeAndConversationsInOrder() throws {
        guard case .slackState(let s) = ServerMsg.decode(from: try fixture("slack-state.json")) else {
            return XCTFail("expected .slackState")
        }
        XCTAssertEqual(s.status.state, .checked)
        XCTAssertEqual(s.workspace?.name, "Sample Workspace")
        XCTAssertEqual(s.me?.name, "Sam Sample")
        XCTAssertTrue(s.markReadAvailable)
        XCTAssertEqual(s.conversations.map(\.id), ["M0TRIO", "D0PAT", "C0SHARED", "G0ONCALL", "C0GENERAL"])
        XCTAssertEqual(s.conversations.map(\.section), [.dms, .dms, .unread, .unread, .channels])
        XCTAssertEqual(s.conversations.map(\.kind), [.mpim, .im, .public, .private, .public])
        XCTAssertTrue(s.conversations[2].isExtShared)
        XCTAssertEqual(s.conversations[3].unread, 5)
        XCTAssertEqual(s.conversations[3].mentions, 1)
    }

    func testElsewhereAndSignedOutStatesCarryReasonAndNoConversations() throws {
        guard case .slackState(let e) = ServerMsg.decode(from: try fixture("slack-state-elsewhere.json")),
              case .slackState(let o) = ServerMsg.decode(from: try fixture("slack-state-signed-out-ended.json"))
        else { return XCTFail("expected .slackState") }
        XCTAssertEqual(e.status.state, .notSetUp)
        XCTAssertEqual(e.status.reason, .elsewhere)
        XCTAssertEqual(e.elsewhereHost, "kobe")
        XCTAssertFalse(e.markReadAvailable)
        XCTAssertTrue(e.conversations.isEmpty)
        XCTAssertEqual(o.status.state, .signedOut)
        XCTAssertEqual(o.status.reason, .signInEnded)
    }

    func testUnknownReasonAndAbsentReason() throws {
        let json = #"{"source":"slack","state":"live_off","reason":"brand_new"}"#
        XCTAssertEqual(try JSONDecoder().decode(FredSourceStatus.self, from: Data(json.utf8)).reason, .unknown)
        let none = #"{"source":"slack","state":"live"}"#
        XCTAssertNil(try JSONDecoder().decode(FredSourceStatus.self, from: Data(none.utf8)).reason)
    }

    func testEveryResultFixtureDecodesAndUnknownRefusalIsOther() throws {
        let all = try frames("slack-result-refusals.json")
        XCTAssertFalse(all.isEmpty)
        for data in all {
            guard case .slackResult(let r) = ServerMsg.decode(from: data) else { return XCTFail("not a slack_result") }
            XCTAssertEqual(r.ok, r.reason == nil)
        }
        let unknown = #"{"type":"slack_result","request_id":"x","op":"sign_in","ok":false,"reason":"from_the_future"}"#
        guard case .slackResult(let r) = ServerMsg.decode(from: Data(unknown.utf8)) else { return XCTFail() }
        XCTAssertEqual(r.reason, .other)
        let noReason = #"{"type":"slack_result","request_id":"x","op":"sign_in","ok":false}"#
        guard case .slackResult(let n) = ServerMsg.decode(from: Data(noReason.utf8)) else { return XCTFail() }
        XCTAssertEqual(n.reason, .other)
    }

    func testConversationFixtureDecodesSegmentsAndPaging() throws {
        let all = try frames("slack-conversation.json")
        guard case .slackConversation(let c) = ServerMsg.decode(from: all[0]) else { return XCTFail() }
        XCTAssertEqual(c.conversation, "C0GENERAL")
        XCTAssertTrue(c.hasMore)
        XCTAssertEqual(c.messages.count, 5)
        XCTAssertEqual(c.messages[0].segments[1], .mention("Olive Other"))
        XCTAssertTrue(c.messages[0].segments.contains(.emoji(unicode: nil, name: "sample_parrot")))
        XCTAssertEqual(c.messages[2].files.map(\.name), ["release-notes.pdf", "diagram.png"])
        XCTAssertTrue(c.messages[1].edited)
        XCTAssertEqual(c.messages[4].replyCount, 2)
        guard case .slackConversation(let t) = ServerMsg.decode(from: all[1]) else { return XCTFail() }
        XCTAssertEqual(t.threadTs, "1796914500.000100")
    }

    func testUnknownSegmentDecodesToUnknown() throws {
        let json = #"{"t":"hologram","x":1}"#
        XCTAssertEqual(try JSONDecoder().decode(SlackSegment.self, from: Data(json.utf8)), .unknown)
    }

    func testNeedsYouFixtureDecodesSlackKindsInOrder() throws {
        guard case .fredState(_, _, let n, let sources) = ServerMsg.decode(from: try fixture("fred-state-needs-you-slack.json")),
              let needs = n else { return XCTFail() }
        XCTAssertEqual(needs.rows.map(\.kind), [.meetingSoon, .vipMail, .slackMention, .slackDm, .slackThread])
        XCTAssertEqual(needs.rows.filter { $0.source == .slack }.count, 3)
        XCTAssertEqual(sources?.last?.source, .slack)
    }
}
