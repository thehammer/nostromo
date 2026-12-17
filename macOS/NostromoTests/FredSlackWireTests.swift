import XCTest
import NostromoKit

// Behavioural spec for the Mac's side of Fred's Slack wire (job S1e): the two verbs the app sends
// (`slack_sign_in`, `slack_sign_out`), the secret-handling of the pasted tokens, the router that matches
// `slack_result` frames to the request that asked, how the Mac decodes the daemon's Slack frames, and what
// the store keeps of them.
//
// Frames are the daemon's goldens in `tests/fixtures/fred/` (synthetic data only). Tokens in them are the
// obvious fakes `xoxp-FAKE-0000-user` / `xapp-FAKE-0000-app`.

final class FredSlackWireTests: XCTestCase {

    private let userToken = "xoxp-FAKE-0000-user"
    private let appToken = "xapp-FAKE-0000-app"

    // MARK: - Fixtures

    private func fixtureData(_ name: String) throws -> Data {
        let root = URL(fileURLWithPath: #filePath)   // …/macOS/NostromoTests/FredSlackWireTests.swift
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        return try Data(contentsOf: root.appendingPathComponent("tests/fixtures/fred/\(name)"))
    }

    private func fixtureObjects(_ name: String) throws -> [[String: Any]] {
        let any = try JSONSerialization.jsonObject(with: try fixtureData(name))
        if let arr = any as? [[String: Any]] { return arr }
        return [try XCTUnwrap(any as? [String: Any])]
    }

    private func decodeFrame(_ object: [String: Any]) throws -> ServerMsg {
        let raw = try JSONSerialization.data(withJSONObject: object)
        return NostromodClient(socketPath: "/dev/null").decode(type_: object["type"] as! String, json: object, raw: raw)
    }

    private func decodeFrame(json: String) throws -> ServerMsg {
        let raw = Data(json.utf8)
        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: raw) as? [String: Any])
        return NostromodClient(socketPath: "/dev/null").decode(type_: object["type"] as! String, json: object, raw: raw)
    }

    private func encoded<T: Encodable>(_ value: T) throws -> NSDictionary {
        let enc = JSONEncoder()
        enc.outputFormatting = [.sortedKeys]
        let data = try enc.encode(value)
        return try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? NSDictionary)
    }

    // MARK: - What the app sends

    func testSignInEncodesToTheDaemonsGoldenWithAndWithoutTheAppTokenAndNonce() throws {
        let golden = try fixtureObjects("client-slack-sign-in.json")
        XCTAssertEqual(golden.count, 2)

        let full = SlackSignInRequest(requestId: "req-sign-in-1", userToken: userToken, appToken: appToken,
                                      operatorNonce: "nonce-FAKE-0000")
        XCTAssertEqual(try encoded(full), golden[0] as NSDictionary)

        let bare = SlackSignInRequest(requestId: "req-sign-in-2", userToken: userToken, appToken: nil,
                                      operatorNonce: nil)
        let sent = try encoded(bare)
        XCTAssertEqual(sent, golden[1] as NSDictionary)
        XCTAssertNil(sent["app_token"], "no app token means no key at all")
        XCTAssertNil(sent["operator_nonce"], "no nonce means no key at all")
    }

    func testSignOutEncodesToTheDaemonsGolden() throws {
        let golden = try fixtureObjects("client-slack-sign-out.json")
        let req = SlackSignOutRequest(requestId: "req-sign-out-1", operatorNonce: "nonce-FAKE-0000")
        XCTAssertEqual(try encoded(req), golden[0] as NSDictionary)
    }

    // MARK: - The tokens are secrets

    func testASignInRequestNeverShowsItsTokensWhenPrintedReflectedOrDumped() {
        let withBoth = SlackSignInRequest(requestId: "req-1", userToken: userToken, appToken: appToken,
                                          operatorNonce: "nonce-FAKE-0000")
        let userOnly = SlackSignInRequest(requestId: "req-2", userToken: userToken, appToken: nil, operatorNonce: nil)
        for request in [withBoth, userOnly] {
            var dumped = ""
            dump(request, to: &dumped)
            let outputs = [String(describing: request), String(reflecting: request), "\(request)", dumped,
                           String(describing: Mirror(reflecting: request).children.map { "\($0.value)" })]
            for text in outputs {
                XCTAssertFalse(text.contains(userToken), "user token leaked: \(text)")
                XCTAssertFalse(text.contains(appToken), "app token leaked: \(text)")
                XCTAssertFalse(text.contains("FAKE-0000-user") || text.contains("FAKE-0000-app"), text)
            }
        }
    }

    // MARK: - Matching answers to requests

    private func result(_ id: String, ok: Bool = true, reason: SlackRefusal? = nil, op: SlackOp = .signIn) -> SlackResult {
        SlackResult(requestId: id, op: op, ok: ok, reason: reason)
    }

    func testAnAnswerReachesTheRequestThatAskedOnceAndIsThenForgotten() {
        let router = SlackRequestRouter()
        var seen: [SlackResult] = []
        router.register(requestId: "a") { seen.append($0) }

        router.deliver(result("a"))
        router.deliver(result("a"))

        XCTAssertEqual(seen.map(\.requestId), ["a"], "the handler runs once")
        XCTAssertEqual(router.pendingCount, 0)
    }

    func testAnAnswerNobodyAskedForIsDroppedAndOthersKeepWaiting() {
        let router = SlackRequestRouter()
        var seen: [String] = []
        router.register(requestId: "a") { seen.append($0.requestId) }

        router.deliver(result("stranger"))

        XCTAssertEqual(seen, [])
        XCTAssertEqual(router.pendingCount, 1)
        router.deliver(result("a"))
        XCTAssertEqual(seen, ["a"])
    }

    func testTwoRequestsInFlightEachGetTheirOwnAnswer() {
        let router = SlackRequestRouter()
        var seen: [String: SlackResult] = [:]
        router.register(requestId: "in") { seen["in"] = $0 }
        router.register(requestId: "out") { seen["out"] = $0 }

        router.deliver(result("out", ok: false, reason: .keychainUnavailable, op: .signOut))
        router.deliver(result("in"))

        XCTAssertEqual(seen["in"]?.ok, true)
        XCTAssertEqual(seen["out"]?.ok, false)
        XCTAssertEqual(seen["out"]?.reason, .keychainUnavailable)
    }

    func testAFailedSendRefusesThatRequestWithTheGivenReason() {
        let router = SlackRequestRouter()
        var seen: SlackResult?
        router.register(requestId: "a") { seen = $0 }

        router.fail(requestId: "a", op: .signIn, reason: .network)

        XCTAssertEqual(seen?.requestId, "a")
        XCTAssertEqual(seen?.ok, false)
        XCTAssertEqual(seen?.reason, .network)
        XCTAssertEqual(seen?.op, .signIn)
        XCTAssertEqual(router.pendingCount, 0)
    }

    func testAConnectionDropRefusesEveryPendingRequestWithTheReasonAndEmptiesTheRouter() {
        let router = SlackRequestRouter()
        var seen: [String: SlackResult] = [:]
        for id in ["a", "b", "c"] { router.register(requestId: id) { seen[id] = $0 } }

        router.failAll(reason: .network)

        XCTAssertEqual(Set(seen.keys), ["a", "b", "c"])
        for (_, r) in seen {
            XCTAssertFalse(r.ok)
            XCTAssertEqual(r.reason, .network)
        }
        XCTAssertEqual(router.pendingCount, 0)

        seen = [:]
        router.deliver(result("a"))
        XCTAssertTrue(seen.isEmpty, "a handler that was failed never runs again")
    }

    // MARK: - How the Mac decodes the daemon's frames

    func testASignedInStateDecodesWithItsWorkspaceAndConversationsInTheDaemonsOrder() throws {
        let frame = try decodeFrame(try fixtureObjects("slack-state.json")[0])
        guard case .slackState(let s) = frame else { return XCTFail("got \(frame)") }
        XCTAssertEqual(s.status.state, .checked)
        XCTAssertEqual(s.workspace?.name, "Sample Workspace")
        XCTAssertEqual(s.conversations.map(\.id), ["M0TRIO", "D0PAT", "C0SHARED", "G0ONCALL", "C0GENERAL"])
    }

    func testAnElsewhereStateDecodesWithTheHostAndNoConversations() throws {
        let frame = try decodeFrame(try fixtureObjects("slack-state-elsewhere.json")[0])
        guard case .slackState(let s) = frame else { return XCTFail("got \(frame)") }
        XCTAssertEqual(s.status.state, .notSetUp)
        XCTAssertEqual(s.status.reason, .elsewhere)
        XCTAssertEqual(s.elsewhereHost, "kobe")
        XCTAssertTrue(s.conversations.isEmpty)
    }

    func testASignedOutStateDecodesWithItsReasonAndNoConversations() throws {
        let frame = try decodeFrame(try fixtureObjects("slack-state-signed-out-ended.json")[0])
        guard case .slackState(let s) = frame else { return XCTFail("got \(frame)") }
        XCTAssertEqual(s.status.state, .signedOut)
        XCTAssertEqual(s.status.reason, .signInEnded)
        XCTAssertTrue(s.conversations.isEmpty)
    }

    func testEveryResultInTheGoldenDecodesWithItsRefusalReason() throws {
        let expected: [String: SlackRefusal?] = [
            "req-refused-1": .notOperatorApp, "req-refused-2": .notSignedIn, "req-refused-3": .badTokenFormat,
            "req-refused-4": .authFailed, "req-refused-5": .missingScopes, "req-refused-6": .unexpectedWriteScopes,
            "req-refused-7": .keychainDenied, "req-refused-8": .keychainUnavailable, "req-refused-9": .unsupportedHost,
            "req-refused-10": .rateLimited, "req-refused-11": .beyondNewest, "req-refused-12": .notFound,
            "req-refused-13": .network, "req-refused-14": .markReadUnavailable, "req-refused-15": .markReadOlder, "req-refused-16": .other,
            "req-ok-1": nil, "req-ok-2": nil, "req-ok-3": nil, "req-ok-4": nil,
        ]
        let frames = try fixtureObjects("slack-result-refusals.json")
        XCTAssertEqual(frames.count, expected.count)
        for object in frames {
            let msg = try decodeFrame(object)
            guard case .slackResult(let r) = msg else { return XCTFail("got \(msg) for \(object)") }
            let want = try XCTUnwrap(expected[r.requestId], "unexpected request id \(r.requestId)")
            XCTAssertEqual(r.ok, want == nil, r.requestId)
            XCTAssertEqual(r.reason, want, r.requestId)
        }
    }

    func testARefusalWordFromANewerDaemonDecodesAsOtherAndDoesNotFailTheFrame() throws {
        let msg = try decodeFrame(json: #"{"type":"slack_result","request_id":"r1","op":"sign_in","ok":false,"reason":"brand_new_reason"}"#)
        guard case .slackResult(let r) = msg else { return XCTFail("got \(msg)") }
        XCTAssertFalse(r.ok)
        XCTAssertEqual(r.reason, .other)

        let noReason = try decodeFrame(json: #"{"type":"slack_result","request_id":"r2","op":"sign_in","ok":false}"#)
        guard case .slackResult(let r2) = noReason else { return XCTFail("got \(noReason)") }
        XCTAssertFalse(r2.ok, "a refusal without a reason is still a refusal")
    }

    func testAStateWithWordsThisAppDoesNotKnowStillDecodes() throws {
        let msg = try decodeFrame(json: """
        {"type":"slack_state","status":{"source":"slack","state":"checked","reason":"something_new","has_data":true},
         "conversations":[{"id":"X1","kind":"hologram","name":"future","unread":1,"mentions":0,"section":"somewhere"}]}
        """)
        guard case .slackState(let s) = msg else { return XCTFail("got \(msg)") }
        XCTAssertEqual(s.conversations.map(\.id), ["X1"])
    }

    // MARK: - What the store keeps

    private func state(_ file: String) throws -> SlackState {
        guard case .slackState(let s) = try decodeFrame(try fixtureObjects(file)[0]) else {
            throw XCTSkip("\(file) did not decode as slack_state")
        }
        return s
    }

    func testASignedOutStateAfterASignedInOneLeavesNoConversationsInTheStore() throws {
        let store = AppStore.shared
        defer { store.applyForTesting(.slackState(SlackState(status: FredSourceStatus(source: .slack, state: .notSetUp)))) }

        store.applyForTesting(.slackState(try state("slack-state.json")))
        XCTAssertEqual(store.slackState?.conversations.count, 5)

        store.applyForTesting(.slackState(try state("slack-state-signed-out-ended.json")))
        XCTAssertEqual(store.slackState?.status.state, .signedOut)
        XCTAssertEqual(store.slackState?.conversations.count, 0, "nothing of the old list survives a sign-out")
    }

    func testAResultFromTheDaemonReachesTheStoresPendingRequest() throws {
        let store = AppStore.shared
        var seen: SlackResult?
        store.slackRequests.register(requestId: "store-req-1") { seen = $0 }

        store.applyForTesting(.slackResult(SlackResult(requestId: "store-req-1", op: .signIn, ok: true)))

        XCTAssertEqual(seen?.ok, true)
    }

    func testLosingTheConnectionRefusesAPendingSignInSoTheSheetNeverHangs() throws {
        let store = AppStore.shared
        defer { store.daemonDisconnectedForTesting() }
        var seen: SlackResult?
        store.slackRequests.register(requestId: "store-req-2") { seen = $0 }

        store.daemonDisconnectedForTesting()

        XCTAssertEqual(seen?.ok, false)
        XCTAssertNotNil(seen?.reason)
    }
}
