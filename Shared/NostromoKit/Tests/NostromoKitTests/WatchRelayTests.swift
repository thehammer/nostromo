// NostromoKit — WatchRelayTests.swift
//
// The Apple Watch pairs THROUGH the iPhone: the watch never opens a network connection. What these guard:
//   * the WatchConnectivity envelope of a relayed request, its reply and its failure round-trip;
//   * the phone relays exactly one request, `POST /v1/watch/pair`, and refuses everything else (another
//     path, another method, an Authorization header or any header outside Content-Type/Accept, a body
//     over 4096 bytes, an answer over 16384 bytes, a dictionary that is not an envelope);
//   * `forward` sends one pinned, bearer-less request with the watch's body untouched, answers with the
//     primary's exact status and body, and never touches the network for a refused or unpaired envelope;
//   * the other two watch messages (the pairing code from the phone, the server-key probe) carry nothing
//     else: no token, no proof, no pin, no addresses.

import XCTest
@testable import NostromoKit

final class WatchRelayTests: XCTestCase {

    private let server = TvServer(host: "tokyo.example", port: 47101)
    private let pin = ServerPin("sha256/" + String(repeating: "A", count: 43))!

    private func pairRequest(body: Data = Data(#"{"code":"483920","name":"Apple Watch"}"#.utf8),
                             headers: [String: String] = ["Content-Type": "application/json",
                                                          "Accept": "application/json"],
                             method: String = "POST",
                             path: String = "/v1/watch/pair") -> WatchRelayRequest {
        WatchRelayRequest(method: method, path: path, headers: headers, body: body)
    }

    private func goldenPairResponse(from filePath: String = #filePath) throws -> Data {
        var url = URL(fileURLWithPath: filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        url = url.appendingPathComponent("tests/fixtures/watch/http-pair-response.json")
        guard FileManager.default.fileExists(atPath: url.path) else {
            XCTFail("fixture not found at \(url.path)")
            throw ActFixtureError.missing
        }
        return try Data(contentsOf: url)
    }

    private func assertRefused(_ request: WatchRelayRequest, _ expected: WatchRelayRefusal,
                               file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertThrowsError(try WatchRelay.validate(request), file: file, line: line) { error in
            XCTAssertEqual(error as? WatchRelayRefusal, expected, file: file, line: line)
        }
    }

    // MARK: - The envelope

    func testARelayedRequestSurvivesTheWatchConnectivityEnvelope() throws {
        let request = pairRequest()

        let message = try WatchRelay.message(for: request)

        XCTAssertEqual(try WatchRelay.request(from: message), request)
    }

    func testAnAnswerSurvivesTheReplyEnvelope() throws {
        let response = WatchRelayResponse(status: 200, headers: ["Retry-After": "30"], body: Data("{}".utf8))

        let reply = try WatchRelay.reply(response)

        XCTAssertEqual(WatchRelay.outcome(fromReply: reply), .success(response))
    }

    func testEachFailureSurvivesTheReplyEnvelope() {
        for failure in [WatchRelayFailure.refused, .notPaired, .keyChanged, .unreachable, .phoneUnreachable] {
            XCTAssertEqual(WatchRelay.outcome(fromReply: WatchRelay.reply(failure: failure)), .failure(failure),
                           "\(failure)")
        }
    }

    func testAReplyThatIsNotAnEnvelopeIsReadAsRefused() {
        XCTAssertEqual(WatchRelay.outcome(fromReply: [:]), .failure(.refused))
        XCTAssertEqual(WatchRelay.outcome(fromReply: ["relay_response": "not data"]), .failure(.refused))
        XCTAssertEqual(WatchRelay.outcome(fromReply: ["relay_response": Data("not json".utf8)]), .failure(.refused))
        XCTAssertEqual(WatchRelay.outcome(fromReply: ["relay_failure": "no_such_failure"]), .failure(.refused))
    }

    func testAnAnswerOverTheCapIsReadAsRefusedByTheWatch() throws {
        // The watch must not trust a reply the phone should have capped.
        let huge = WatchRelayResponse(status: 200, body: Data(count: WatchRelay.maxResponseBody + 1))
        let encoded = try JSONEncoder().encode(huge)

        XCTAssertEqual(WatchRelay.outcome(fromReply: [WatchRelay.responseKey: encoded]), .failure(.refused))
    }

    // MARK: - What the phone relays

    func testThePairRequestIsAllowed() {
        XCTAssertNoThrow(try WatchRelay.validate(pairRequest()))
        XCTAssertNoThrow(try WatchRelay.validate(pairRequest(headers: [:])), "no headers at all is fine")
        XCTAssertNoThrow(try WatchRelay.validate(pairRequest(headers: ["content-type": "application/json",
                                                                       "ACCEPT": "application/json"])),
                         "header names are compared case-insensitively")
    }

    func testAnyOtherPathIsRefused() {
        for path in ["/v1/watch/snapshot", "/v1/watch/act", "/v1/watch/pair/x", "/v1/watch/PAIR",
                     "/v1/watch/pair/", "/v1/watch/pair?x=1", "/v1/devices", ""] {
            assertRefused(pairRequest(path: path), .path)
        }
    }

    func testAnyMethodButPostIsRefused() {
        for method in ["GET", "PUT", "DELETE", "post", "HEAD"] {
            assertRefused(pairRequest(method: method), .method)
        }
    }

    func testAnAuthorizationHeaderIsRefusedInAnyCasing() {
        for name in ["Authorization", "authorization", "AUTHORIZATION"] {
            assertRefused(pairRequest(headers: ["Content-Type": "application/json", name: "Bearer x"]),
                          .header(name))
        }
    }

    func testAnyHeaderOutsideContentTypeAndAcceptIsRefused() {
        for name in ["Origin", "Cookie", "X-Foo"] {
            assertRefused(pairRequest(headers: [name: "v"]), .header(name))
        }
    }

    func testARequestBodyOver4096BytesIsRefusedAndExactly4096IsNot() {
        assertRefused(pairRequest(body: Data(count: 4097)), .bodyTooLarge)
        XCTAssertNoThrow(try WatchRelay.validate(pairRequest(body: Data(count: 4096))))
    }

    func testAnAnswerBodyOver16384BytesIsRefusedAndExactly16384IsNot() {
        XCTAssertThrowsError(try WatchRelay.validate(WatchRelayResponse(status: 200,
                                                                        body: Data(count: 16385)))) { error in
            XCTAssertEqual(error as? WatchRelayRefusal, .responseTooLarge)
        }
        XCTAssertNoThrow(try WatchRelay.validate(WatchRelayResponse(status: 200, body: Data(count: 16384))))
    }

    func testAnEnvelopeIsNotBuiltForARefusedRequest() {
        XCTAssertThrowsError(try WatchRelay.message(for: pairRequest(path: "/v1/watch/act")))
        XCTAssertThrowsError(try WatchRelay.reply(WatchRelayResponse(status: 200, body: Data(count: 16385))))
    }

    func testADictionaryThatIsNotAnEnvelopeIsMalformed() {
        let notEnvelopes: [[String: Any]] = [
            [:],
            ["something": "else"],
            ["relay": "a string, not Data"],
            ["relay": Data("not json".utf8)],
            ["relay": Data(#"{"method":"POST"}"#.utf8)],
        ]
        for message in notEnvelopes {
            XCTAssertThrowsError(try WatchRelay.request(from: message)) { error in
                XCTAssertEqual(error as? WatchRelayRefusal, .malformed, "\(message)")
            }
        }
    }

    func testAnEnvelopeCarryingARefusedRequestIsRefusedOnTheWayIn() throws {
        // Built by hand, as a hostile watch could: the phone validates what it decodes.
        let hostile = pairRequest(path: "/v1/watch/act")
        let message: [String: Any] = [WatchRelay.requestKey: try JSONEncoder().encode(hostile)]

        XCTAssertThrowsError(try WatchRelay.request(from: message)) { error in
            XCTAssertEqual(error as? WatchRelayRefusal, .path)
        }
    }

    // MARK: - The one forward

    func testAValidPairMessageIsForwardedOnceAndPinnedWithNoBearerAndTheBodyUntouched() async throws {
        let golden = try goldenPairResponse()
        let transport = FakeTvTransport([.respond(TvResponse(status: 200, body: golden))])
        let request = pairRequest()

        let reply = await WatchRelay.forward(message: try WatchRelay.message(for: request), server: server,
                                             pin: pin, transport: transport)

        XCTAssertEqual(transport.requests.count, 1)
        let sent = try XCTUnwrap(transport.requests.first)
        XCTAssertEqual(sent.path, "/v1/watch/pair")
        XCTAssertEqual(sent.server, server)
        XCTAssertNil(sent.bearer)
        XCTAssertEqual(sent.pin, .pinned(pin))
        XCTAssertEqual(sent.body, request.body, "byte for byte what the watch sent")
        XCTAssertEqual(WatchRelay.outcome(fromReply: reply),
                       .success(WatchRelayResponse(status: 200, body: golden)), "the exact status and body")
    }

    func testTheErrorStatusesOfThePrimaryReachTheWatchUnchanged() async throws {
        for status in [400, 410, 500] {
            let body = Data(#"{"error":"x"}"#.utf8)
            let transport = FakeTvTransport([.respond(TvResponse(status: status, body: body))])

            let reply = await WatchRelay.forward(message: try WatchRelay.message(for: pairRequest()),
                                                 server: server, pin: pin, transport: transport)

            XCTAssertEqual(WatchRelay.outcome(fromReply: reply),
                           .success(WatchRelayResponse(status: status, body: body)), "\(status)")
        }
    }

    func testARetryAfterOfThePrimaryIsCarriedAsAHeader() async throws {
        let body = Data(#"{"error":"too_many"}"#.utf8)
        let transport = FakeTvTransport([.respond(TvResponse(status: 429, body: body, retryAfter: 30))])

        let reply = await WatchRelay.forward(message: try WatchRelay.message(for: pairRequest()),
                                             server: server, pin: pin, transport: transport)

        guard case .success(let response) = WatchRelay.outcome(fromReply: reply) else {
            return XCTFail("expected an answer, got \(reply)")
        }
        XCTAssertEqual(response.status, 429)
        XCTAssertEqual(response.headers["Retry-After"], "30")
        XCTAssertEqual(response.body, body)
    }

    func testAnEnvelopeThatIsNotAllowedIsRefusedAndTheNetworkIsNeverTouched() async throws {
        let transport = FakeTvTransport([.ok(Data("{}".utf8))])
        let hostile: [String: Any] = [WatchRelay.requestKey: try JSONEncoder().encode(
            pairRequest(headers: ["Authorization": "Bearer stolen"]))]

        for message in [hostile, [:], ["relay": "junk"]] as [[String: Any]] {
            let reply = await WatchRelay.forward(message: message, server: server, pin: pin, transport: transport)
            XCTAssertEqual(WatchRelay.outcome(fromReply: reply), .failure(.refused))
        }
        XCTAssertTrue(transport.requests.isEmpty)
    }

    func testAPhoneWithNoPairingAnswersNotPairedAndNeverTouchesTheNetwork() async throws {
        let transport = FakeTvTransport([.ok(Data("{}".utf8))])

        let reply = await WatchRelay.forward(message: try WatchRelay.message(for: pairRequest()),
                                             server: server, pin: nil, transport: transport)

        XCTAssertEqual(WatchRelay.outcome(fromReply: reply), .failure(.notPaired))
        XCTAssertTrue(transport.requests.isEmpty)
    }

    func testAChangedServerKeyIsReportedAsKeyChanged() async throws {
        let transport = FakeTvTransport([.fail(.keyChanged)])

        let reply = await WatchRelay.forward(message: try WatchRelay.message(for: pairRequest()),
                                             server: server, pin: pin, transport: transport)

        XCTAssertEqual(WatchRelay.outcome(fromReply: reply), .failure(.keyChanged))
    }

    func testAnUnreachablePrimaryOrANonP256KeyIsReportedAsUnreachable() async throws {
        for error in [TvTransportError.unreachable, .notP256] {
            let transport = FakeTvTransport([.fail(error)])

            let reply = await WatchRelay.forward(message: try WatchRelay.message(for: pairRequest()),
                                                 server: server, pin: pin, transport: transport)

            XCTAssertEqual(WatchRelay.outcome(fromReply: reply), .failure(.unreachable), "\(error)")
        }
    }

    func testAnAnswerOverTheCapIsNotRelayedToTheWatch() async throws {
        let transport = FakeTvTransport([.respond(TvResponse(status: 200, body: Data(count: 16385)))])

        let reply = await WatchRelay.forward(message: try WatchRelay.message(for: pairRequest()),
                                             server: server, pin: pin, transport: transport)

        XCTAssertEqual(WatchRelay.outcome(fromReply: reply), .failure(.refused))
    }

    // MARK: - The other two watch messages

    func testThePairingMessageCarriesExactlyTheCodeAndItsExpiry() throws {
        let message = WatchLinkMessage.pair(code: "483920", expiresAtMs: 1_733_400_301_000)

        XCTAssertEqual(Set(message.keys), ["pair"])
        let inner = try XCTUnwrap(message["pair"] as? [String: Any])
        XCTAssertEqual(Set(inner.keys), ["code", "expires_at_ms"])
        XCTAssertEqual(inner["code"] as? String, "483920")
        XCTAssertEqual((inner["expires_at_ms"] as? NSNumber)?.uint64Value, 1_733_400_301_000)
        let text = String(decoding: try JSONSerialization.data(withJSONObject: message), as: UTF8.self)
        for word in ["token", "proof", "pin", "addresses"] {
            XCTAssertFalse(text.contains(word), "the watch is told nothing but the code: found \(word)")
        }
    }

    func testThePairingMessageRoundTrips() throws {
        let message = WatchLinkMessage.pair(code: "483920", expiresAtMs: 1_733_400_301_000)

        let payload = try XCTUnwrap(WatchLinkMessage.pairPayload(from: message))

        XCTAssertEqual(payload.code, "483920")
        XCTAssertEqual(payload.expiresAtMs, 1_733_400_301_000)
    }

    func testAMessageThatIsNotAPairingIsNotReadAsOne() {
        XCTAssertNil(WatchLinkMessage.pairPayload(from: [:]))
        XCTAssertNil(WatchLinkMessage.pairPayload(from: ["pair": "483920"]))
        XCTAssertNil(WatchLinkMessage.pairPayload(from: ["pair": ["code": "483920"]]))
        XCTAssertNil(WatchLinkMessage.pairPayload(from: ["pair": ["expires_at_ms": NSNumber(value: 1)]]))
    }

    func testTheKeyProbeRoundTrips() {
        XCTAssertTrue(WatchLinkMessage.isProbeRequest(WatchLinkMessage.probeRequest()))
        XCTAssertFalse(WatchLinkMessage.isProbeRequest([:]))
        XCTAssertFalse(WatchLinkMessage.isProbeRequest(WatchLinkMessage.pair(code: "1", expiresAtMs: 1)))

        let reply = WatchLinkMessage.probeReply(fingerprint: "4F2A 91C3 7B10 E5D2")
        XCTAssertEqual(WatchLinkMessage.fingerprint(fromProbeReply: reply), "4F2A 91C3 7B10 E5D2")
        XCTAssertNil(WatchLinkMessage.fingerprint(fromProbeReply: WatchLinkMessage.probeReply(fingerprint: nil)))
        XCTAssertNil(WatchLinkMessage.fingerprint(fromProbeReply: [:]))
    }
}
