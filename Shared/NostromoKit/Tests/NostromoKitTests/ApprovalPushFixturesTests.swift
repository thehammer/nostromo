// NostromoKit — ApprovalPushFixturesTests.swift
//
// The approval push, as the daemon's slice-2b tests pin it, read from the shared fixtures so the phone
// and the primary cannot drift apart:
//
//   tests/fixtures/push-vocab/approval.json       the push's user-info and its lock-screen vocabulary
//   tests/fixtures/push-vocab/approval_wire.json  the push frames, both directions
//   tests/fixtures/push-detail/approval_detail.json  the `push_detail` answers an approval gets
//
// What the phone must do with them: read an approval's user-info as an approval (alert, badge-only and
// withdrawal), decode the frames the daemon sends, encode the frames it expects, and never turn an
// approval notification's words into anything but the contract.

import XCTest
@testable import NostromoKit

final class ApprovalPushFixturesTests: XCTestCase {

    // MARK: Fixtures

    private func load(_ url: URL) throws -> [String: Any] {
        XCTAssertTrue(FileManager.default.fileExists(atPath: url.path), "fixture not found at \(url.path)")
        let object = try JSONSerialization.jsonObject(with: Data(contentsOf: url))
        return try XCTUnwrap(object as? [String: Any])
    }

    /// The repo root, found from this file's path (`<repo>/Shared/NostromoKit/Tests/NostromoKitTests/<file>`).
    private func repoRoot() -> URL {
        var url = URL(fileURLWithPath: "\(#filePath)")
        for _ in 0..<5 { url.deleteLastPathComponent() }
        return url
    }

    private func vocabFixture() throws -> [String: Any] {
        try load(repoRoot().appendingPathComponent("tests/fixtures/push-vocab/approval.json"))
    }

    private func wireFixture() throws -> [String: Any] {
        try load(repoRoot().appendingPathComponent("tests/fixtures/push-vocab/approval_wire.json"))
    }

    private func detailFixture() throws -> [String: Any] {
        try load(repoRoot().appendingPathComponent("tests/fixtures/push-detail/approval_detail.json"))
    }

    private func section(_ name: String, of fixture: [String: Any]) throws -> [String: Any] {
        try XCTUnwrap(fixture[name] as? [String: Any], "fixture section \(name)")
    }

    private func data(_ object: [String: Any]) throws -> Data {
        try JSONSerialization.data(withJSONObject: object)
    }

    private func encoded(_ value: some Encodable) throws -> NSDictionary {
        try XCTUnwrap(JSONSerialization.jsonObject(with: JSONEncoder().encode(value)) as? NSDictionary)
    }

    // MARK: - The user-info the push carries

    func testAnApprovalAlertIsReadAsAnApprovalThatStillNeedsYou() throws {
        let info = try section("alert", of: section("user_info", of: vocabFixture()))
        let payload = try XCTUnwrap(PushPayload.parse(userInfo: info))
        XCTAssertEqual(payload.kind, .approval)
        XCTAssertEqual(payload.host, "sendai")
        XCTAssertEqual(payload.item, "0123456789abcdef")
        XCTAssertFalse(payload.resolved)
    }

    func testABadgeOnlyApprovalAndAWithdrawalAreReadAsResolved() throws {
        let userInfo = try section("user_info", of: vocabFixture())
        for name in ["badge_only", "withdrawal"] {
            let payload = try XCTUnwrap(PushPayload.parse(userInfo: section(name, of: userInfo)), name)
            XCTAssertEqual(payload.kind, .approval, name)
            XCTAssertEqual(payload.host, "sendai", name)
            XCTAssertEqual(payload.item, "0123456789abcdef", name)
            XCTAssertTrue(payload.resolved, name)
        }
    }

    func testTheFixtureHoldsTheThreeUserInfoShapesAndAVocabulary() throws {
        let fixture = try vocabFixture()
        XCTAssertEqual(Set(try section("user_info", of: fixture).keys), ["alert", "badge_only", "withdrawal"])
        XCTAssertGreaterThanOrEqual(try XCTUnwrap(fixture["vocabulary"] as? [[String: Any]]).count, 20,
                                    "the vocabulary was read")
    }

    // MARK: - The lock-screen vocabulary stays the contract

    func testNoVocabularyEntryIsEverReplacedByARequestsWords() throws {
        let entries = try XCTUnwrap(vocabFixture()["vocabulary"] as? [[String: Any]])
        let wordsOfTheRequest = "Allow Bash: rm -rf ~/Documents?"
        for entry in entries {
            let title = try XCTUnwrap(entry["title"] as? String)
            let body = try XCTUnwrap(entry["body"] as? String)
            let host = try XCTUnwrap(entry["host"] as? String)
            let contract = NotificationContent(title: title, body: body)

            // The alert as the primary builds it parses as an approval for that host...
            let payload = try XCTUnwrap(PushPayload.parse(userInfo: [
                "aps": ["alert": ["title": title, "body": body]],
                "item": "0123456789abcdef", "kind": "approval", "host": host,
            ]), title)
            XCTAssertEqual(payload.kind, .approval, title)

            // ...and even a primary that answered with the request's text could not put it on the lock screen.
            let answer = PushDetailWire(itemRef: payload.item, waiting: true, text: wordsOfTheRequest,
                                        host: host, tag: "claudia-7f3a9c")
            XCTAssertEqual(NotificationContentComposer.compose(contract: contract, payload: payload, detail: answer),
                           contract, "\(title) / \(body)")
        }
    }

    // MARK: - The frames the daemon sends

    func testPushStatusWithTheApprovalKindSwitchedOffDecodes() throws {
        let frame = try section("push_status", of: wireFixture())
        guard case .pushStatus(let status) = ServerMsg.decode(from: try data(frame)) else {
            return XCTFail("push_status did not decode")
        }
        XCTAssertFalse(status.prefs.kinds.approval)
        XCTAssertTrue(status.prefs.kinds.mother)
        XCTAssertTrue(status.prefs.kinds.decision)
        XCTAssertTrue(status.prefs.kinds.review)
        XCTAssertFalse(status.prefs.kinds.enabled(.approval))
        XCTAssertEqual(status.hostClasses, ["sendai": .personal])
        XCTAssertEqual(status.workOwners, ["Carefeed"])
    }

    func testPushWaitingWithAnApprovalItemDecodesAndCountsInTheBadge() throws {
        let frame = try section("push_waiting", of: wireFixture())
        guard case .pushWaiting(let items, let badge) = ServerMsg.decode(from: try data(frame)) else {
            return XCTFail("push_waiting did not decode")
        }
        XCTAssertEqual(badge, 1)
        XCTAssertEqual(items, [PushWaitingItemWire(
            itemRef: "0123456789abcdef", kind: .approval, host: "sendai", ref: nil, mayAnswer: true,
            agentClass: "perri", since: Date(timeIntervalSince1970: 1_797_242_400), tag: "claudia-7f3a9c")])
    }

    // MARK: - The frames the phone sends

    func testRegisterPushSaysThisBuildCanShowAnApprovalAndHasTheExtension() throws {
        let golden = try section("register_push", of: wireFixture()) as NSDictionary
        let message = ClientRegisterPush(
            apnsToken: String(repeating: "ab", count: 32), environment: .production, tz: "America/Chicago",
            capabilities: PushCapabilitiesWire(nse: true, nseWithdraw: false, approvals: true))
        XCTAssertEqual(try encoded(message), golden)
    }

    func testSetPushPrefsWithTheApprovalKindOffEncodesTheGolden() throws {
        let golden = try section("set_push_prefs", of: wireFixture()) as NSDictionary
        let prefs = PushPrefsWire(kinds: PushKindsWire(mother: true, decision: true, review: true, approval: false),
                                  quiet: PushQuietWire(start: "22:00", end: "07:00", enabled: true),
                                  eveningSummary: "17:30", tz: "UTC")
        XCTAssertEqual(try encoded(ClientSetPushPrefs(prefs: prefs)), golden)
    }

    func testThePrefsOfTheGoldenSurviveADecodeAndAnEncode() throws {
        let golden = try section("prefs", of: section("set_push_prefs", of: wireFixture()))
        let prefs = try JSONDecoder().decode(PushPrefsWire.self, from: try data(golden))
        XCTAssertFalse(prefs.kinds.approval)
        XCTAssertEqual(try encoded(prefs), golden as NSDictionary)
    }

    // MARK: - The answers a tapped approval gets

    func testAWaitingAnswerNamesTheSessionByItsTag() throws {
        let frame = try section("waiting_with_tag", of: detailFixture())
        let detail = try XCTUnwrap(PushDetailWire.parse(try data(frame)))
        XCTAssertEqual(detail.itemRef, "0123456789abcdef")
        XCTAssertTrue(detail.waiting)
        XCTAssertEqual(detail.host, "sendai")
        XCTAssertEqual(detail.tag, "claudia-7f3a9c")
    }

    func testAWaitingAnswerThatWithholdsTheTagStillParsesWithNoTag() throws {
        let frame = try section("waiting_without_tag", of: detailFixture())
        let detail = try XCTUnwrap(PushDetailWire.parse(try data(frame)))
        XCTAssertTrue(detail.waiting)
        XCTAssertEqual(detail.host, "sendai")
        XCTAssertNil(detail.tag)
    }

    func testAnAnswerThatNoLongerWaitsParsesWithNoTagAndNoHost() throws {
        let frame = try section("not_waiting", of: detailFixture())
        let detail = try XCTUnwrap(PushDetailWire.parse(try data(frame)))
        XCTAssertEqual(detail.itemRef, "fedcba9876543210")
        XCTAssertFalse(detail.waiting)
        XCTAssertNil(detail.tag)
        XCTAssertNil(detail.text)
    }

    func testEachFixtureAnswerRoutesAsTheOperatorWouldExpect() throws {
        let fixture = try detailFixture()
        let payload = PushPayload(item: "0123456789abcdef", kind: .approval, host: "sendai", ref: nil)
        let offline = ApprovalRoute.Context(waiting: [], connected: false)
        let withTag = try XCTUnwrap(PushDetailWire.parse(data(section("waiting_with_tag", of: fixture))))
        // The primary's tag opens a chat only for a session the host lists (what a person could open by hand).
        let listed = ApprovalRoute.Context(waiting: [],
                                           focuses: [ApprovalRoute.Session(host: "sendai", tag: "claudia-7f3a9c")],
                                           connected: false)
        XCTAssertEqual(ApprovalRoute.resolve(payload: payload, detail: withTag, context: listed),
                       .chat(host: "sendai", tag: "claudia-7f3a9c"))
        XCTAssertEqual(ApprovalRoute.resolve(payload: payload, detail: withTag, context: offline), .unavailable)
        let withoutTag = try XCTUnwrap(PushDetailWire.parse(data(section("waiting_without_tag", of: fixture))))
        XCTAssertEqual(ApprovalRoute.resolve(payload: payload, detail: withoutTag, context: offline), .unavailable)
    }
}
