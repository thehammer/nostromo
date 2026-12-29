// NostromoKit — WatchRelayTests.swift
//
// The Apple Watch pairs and reads THROUGH the iPhone: the watch never opens a network connection. What these guard:
//   * the WatchConnectivity envelope of a relayed request, its reply and its failure round-trip;
//   * the phone relays exactly two requests, `POST /v1/watch/pair` and `POST /v1/watch/snapshot`, and
//     refuses everything else (another path, another method, a header outside Content-Type/Accept,
//     `Authorization` anywhere but the snapshot, one header name twice in two casings, a body over 64 KiB,
//     an answer over 1 MiB, a dictionary that is not an envelope);
//   * `forward` sends one pinned request with the watch's headers and body untouched and no credential of
//     the phone's own, answers with the primary's exact status and body (plus Retry-After and
//     Content-Type), and never touches the network for a refused or unpaired envelope;
//   * the only thing the phone holds on to is the latest successful snapshot body, as the application
//     context, cleared when the watch is revoked (`contextUpdate`);
//   * the other two watch messages (the pairing code from the phone, the server-key probe) carry nothing
//     else: no token, no proof, no pin, no addresses;
//   * WatchConnectivity carries only about 64 KB, so `fittingLink` turns an encoded reply over
//     `maxLinkPayload` into `.tooLarge` (never a truncated body) and tells the watch in the context;
//   * no header value may carry CR, LF or NUL.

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

    private func snapshotRequest(body: Data = Data("{}".utf8),
                                 headers: [String: String] = ["Authorization": "Bearer watch-token",
                                                              "Content-Type": "application/json",
                                                              "Accept": "application/json"],
                                 method: String = "POST") -> WatchRelayRequest {
        WatchRelayRequest(method: method, path: "/v1/watch/snapshot", headers: headers, body: body)
    }

    private func assertRefusedForAHeader(_ request: WatchRelayRequest,
                                         file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertThrowsError(try WatchRelay.validate(request), file: file, line: line) { error in
            guard case .header? = error as? WatchRelayRefusal else {
                return XCTFail("expected a header refusal, got \(error)", file: file, line: line)
            }
        }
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
        for path in ["/v1/watch/act", "/v1/watch/attach", "/v1/watch/pair/x", "/v1/watch/PAIR",
                     "/v1/watch/pair/", "/v1/watch/pair?x=1", "/v1/watch/snapshot/",
                     "/v1/watch/snapshot?x=1", "/v1/watch/SNAPSHOT", "/v1/devices", ""] {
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

    func testARequestBodyOver64KiBIsRefusedAndExactly64KiBIsNot() {
        XCTAssertEqual(WatchRelay.maxRequestBody, 65_536)
        for request in [pairRequest(body: Data(count: 65_537)), snapshotRequest(body: Data(count: 65_537))] {
            assertRefused(request, .bodyTooLarge)
        }
        XCTAssertNoThrow(try WatchRelay.validate(pairRequest(body: Data(count: 65_536))))
        XCTAssertNoThrow(try WatchRelay.validate(snapshotRequest(body: Data(count: 65_536))))
    }

    func testAnAnswerBodyOver1MiBIsRefusedAndExactly1MiBIsNot() {
        XCTAssertEqual(WatchRelay.maxResponseBody, 1_048_576)
        XCTAssertThrowsError(try WatchRelay.validate(WatchRelayResponse(status: 200,
                                                                        body: Data(count: 1_048_577)))) { error in
            XCTAssertEqual(error as? WatchRelayRefusal, .responseTooLarge)
        }
        XCTAssertNoThrow(try WatchRelay.validate(WatchRelayResponse(status: 200, body: Data(count: 1_048_576))))
    }

    // MARK: - The snapshot request

    func testTheSnapshotRequestIsAllowedWithItsAuthorizationInAnyCasing() {
        XCTAssertEqual(WatchRelay.snapshotPath, "/v1/watch/snapshot")
        XCTAssertNoThrow(try WatchRelay.validate(snapshotRequest()))
        XCTAssertNoThrow(try WatchRelay.validate(snapshotRequest(headers: ["authorization": "Bearer t",
                                                                           "CONTENT-TYPE": "application/json",
                                                                           "accept": "application/json"])))
    }

    func testTheSnapshotRequestMayCarryNoOtherHeader() {
        for name in ["Origin", "Cookie", "X-Foo", "Proxy-Authorization"] {
            assertRefused(snapshotRequest(headers: ["Authorization": "Bearer t", name: "v"]), .header(name))
        }
    }

    func testTheSnapshotRequestIsPostOnly() {
        for method in ["GET", "post", "DELETE"] {
            assertRefused(snapshotRequest(method: method), .method)
        }
    }

    func testOneHeaderNameTwiceInDifferentCasingIsRefused() {
        assertRefusedForAHeader(snapshotRequest(headers: ["Authorization": "Bearer a",
                                                          "authorization": "Bearer b"]))
        assertRefusedForAHeader(snapshotRequest(headers: ["Content-Type": "application/json",
                                                          "content-type": "text/plain"]))
        assertRefusedForAHeader(pairRequest(headers: ["Accept": "application/json", "ACCEPT": "*/*"]))
    }

    func testASnapshotRequestSurvivesTheWatchConnectivityEnvelope() throws {
        let request = snapshotRequest()

        XCTAssertEqual(try WatchRelay.request(from: WatchRelay.message(for: request)), request)
    }

    func testAnEnvelopeIsNotBuiltForARefusedRequest() {
        XCTAssertThrowsError(try WatchRelay.message(for: pairRequest(path: "/v1/watch/act")))
        XCTAssertThrowsError(try WatchRelay.reply(WatchRelayResponse(status: 200, body: Data(count: 1_048_577))))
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
        XCTAssertEqual(sent.headers, request.headers, "the watch's headers and nothing of the phone's")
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
        let transport = FakeTvTransport([.respond(TvResponse(status: 200, body: Data(count: 1_048_577)))])

        let reply = await WatchRelay.forward(message: try WatchRelay.message(for: pairRequest()),
                                             server: server, pin: pin, transport: transport)

        XCTAssertEqual(WatchRelay.outcome(fromReply: reply), .failure(.tooLarge))
    }

    // MARK: - Forwarding the snapshot

    private func forwardSnapshot(_ response: TvResponse) async throws
        -> (message: [String: Any], reply: [String: Any]) {
        let message = try WatchRelay.message(for: snapshotRequest())
        let reply = await WatchRelay.forward(message: message, server: server, pin: pin,
                                             transport: FakeTvTransport([.respond(response)]))
        return (message, reply)
    }

    func testTheSnapshotIsForwardedPinnedWithTheWatchsAuthorizationVerbatimAndBytesUnchangedBothWays() async throws {
        let golden = try goldenWatchSnapshot()
        // Spacing and key order a re-encoder would not keep.
        let request = snapshotRequest(body: Data("{ \"z\":1,  \"a\":2 }\n".utf8),
                                      headers: ["authorization": "Bearer  Wa+tch/T0ken=",
                                                "Content-Type": "application/json",
                                                "Accept": "application/json"])
        let transport = FakeTvTransport([.respond(TvResponse(status: 200, body: golden,
                                                             contentType: "application/json"))])

        let reply = await WatchRelay.forward(message: try WatchRelay.message(for: request), server: server,
                                             pin: pin, transport: transport)

        XCTAssertEqual(transport.requests.count, 1)
        let sent = try XCTUnwrap(transport.requests.first)
        XCTAssertEqual(sent.path, "/v1/watch/snapshot")
        XCTAssertEqual(sent.server, server)
        XCTAssertEqual(sent.pin, .pinned(pin))
        XCTAssertNil(sent.bearer, "the phone never adds its own credential")
        XCTAssertEqual(sent.headers, request.headers)
        XCTAssertEqual(sent.body, request.body)
        XCTAssertEqual(WatchRelay.outcome(fromReply: reply),
                       .success(WatchRelayResponse(status: 200, headers: ["Content-Type": "application/json"],
                                                   body: golden)))
    }

    func testTheReplyCarriesOnlyRetryAfterAndContentTypeAsHeaders() async throws {
        let body = Data(#"{"error":"rate_limited"}"#.utf8)

        let (_, reply) = try await forwardSnapshot(TvResponse(status: 429, body: body, retryAfter: 12,
                                                              contentType: "application/json"))

        XCTAssertEqual(WatchRelay.outcome(fromReply: reply),
                       .success(WatchRelayResponse(status: 429,
                                                   headers: ["Retry-After": "12",
                                                             "Content-Type": "application/json"],
                                                   body: body)))
    }

    func testAnAnswerOfExactly1MiBIsRelayed() async throws {
        let body = Data(repeating: 0x61, count: 1_048_576)

        let (_, reply) = try await forwardSnapshot(TvResponse(status: 200, body: body))

        XCTAssertEqual(WatchRelay.outcome(fromReply: reply), .success(WatchRelayResponse(status: 200, body: body)))
    }

    func testTheRealTransportPutsTheForwardedHeadersOnTheWireVerbatim() throws {
        let request = TvRequest(server: server, path: "/v1/watch/snapshot", body: Data("{}".utf8), bearer: nil,
                                pin: .pinned(pin),
                                headers: ["Authorization": "Bearer  Wa+tch/T0ken=", "Accept": "application/json",
                                          "Content-Type": "application/json"])

        let urlRequest = try XCTUnwrap(TvURLSessionTransport.makeRequest(request))

        XCTAssertEqual(urlRequest.value(forHTTPHeaderField: "Authorization"), "Bearer  Wa+tch/T0ken=")
        XCTAssertEqual(urlRequest.value(forHTTPHeaderField: "Accept"), "application/json")
        XCTAssertEqual(urlRequest.value(forHTTPHeaderField: "Content-Type"), "application/json")
        XCTAssertNil(urlRequest.value(forHTTPHeaderField: "Origin"))
        XCTAssertEqual(urlRequest.httpBody, Data("{}".utf8))
    }

    // MARK: - What the phone keeps (the application context)

    func testASuccessfulSnapshotBecomesTheApplicationContextByteForByte() async throws {
        let golden = try goldenWatchSnapshot()
        let (message, reply) = try await forwardSnapshot(TvResponse(status: 200, body: golden,
                                                                    contentType: "application/json"))

        let update = try XCTUnwrap(WatchRelay.contextUpdate(message: message, reply: reply))

        XCTAssertEqual(WatchRelay.snapshotContextKey, "watch_snapshot")
        XCTAssertEqual(Array(update.keys), ["watch_snapshot"], "the body and nothing else: no token, no headers")
        XCTAssertEqual(update["watch_snapshot"] as? Data, golden)
    }

    func testARevokedOrUnknownWatchClearsTheApplicationContext() async throws {
        for word in ["revoked", "unknown"] {
            let (message, reply) = try await forwardSnapshot(
                TvResponse(status: 401, body: Data(#"{"error":"\#(word)"}"#.utf8)))

            let update = WatchRelay.contextUpdate(message: message, reply: reply)

            XCTAssertNotNil(update, word)
            XCTAssertEqual(update?.isEmpty, true, word)
        }
    }

    func testAnyOtherAnswerToASnapshotLeavesTheApplicationContextAlone() async throws {
        let answers: [(Int, String)] = [
            (401, #"{"error":"not_a_watch"}"#), (401, "{}"), (401, ""), (401, "revoked"),
            (403, #"{"error":"revoked"}"#), (426, "{}"), (429, #"{"error":"rate_limited"}"#),
            (500, "{}"), (503, #"{"error":"snapshot_unavailable"}"#),
        ]
        for (status, body) in answers {
            let (message, reply) = try await forwardSnapshot(TvResponse(status: status, body: Data(body.utf8)))

            XCTAssertNil(WatchRelay.contextUpdate(message: message, reply: reply), "\(status) \(body)")
        }
    }

    func testARelayFailureLeavesTheApplicationContextAlone() throws {
        let message = try WatchRelay.message(for: snapshotRequest())

        for failure in [WatchRelayFailure.refused, .notPaired, .keyChanged, .unreachable, .phoneUnreachable] {
            XCTAssertNil(WatchRelay.contextUpdate(message: message, reply: WatchRelay.reply(failure: failure)),
                         "\(failure)")
        }
        XCTAssertNil(WatchRelay.contextUpdate(message: message, reply: [:]))
    }

    func testAPairExchangeNeverTouchesTheApplicationContext() throws {
        let message = try WatchRelay.message(for: pairRequest())
        let paired = try WatchRelay.reply(WatchRelayResponse(status: 200, body: try goldenPairResponse()))
        let revoked = try WatchRelay.reply(WatchRelayResponse(status: 401,
                                                              body: Data(#"{"error":"revoked"}"#.utf8)))

        XCTAssertNil(WatchRelay.contextUpdate(message: message, reply: paired), "the pair answer holds a token")
        XCTAssertNil(WatchRelay.contextUpdate(message: message, reply: revoked))
    }

    func testAMessageThatIsNotARelayEnvelopeNeverTouchesTheApplicationContext() throws {
        let ok = try WatchRelay.reply(WatchRelayResponse(status: 200, body: Data("{}".utf8)))
        let messages: [[String: Any]] = [[:], WatchLinkMessage.probeRequest(), ["relay": Data("junk".utf8)]]

        for message in messages {
            XCTAssertNil(WatchRelay.contextUpdate(message: message, reply: ok), "\(message)")
        }
    }

    // MARK: - What fits on the watch link

    private func phoneReply(_ response: TvResponse) async throws -> (message: [String: Any], reply: [String: Any]) {
        let message = try WatchRelay.message(for: snapshotRequest())
        let answer = await WatchRelay.forward(message: message, server: server, pin: pin,
                                              transport: FakeTvTransport([.respond(response)]))
        return (message, WatchRelay.fittingLink(answer))
    }

    /// A primary answer whose ENCODED reply is exactly `size` bytes. Base64 grows the body in steps of 4, so
    /// the last 0...3 bytes come from the Content-Type. No "/" anywhere, which JSON would escape.
    private func answer(encodingTo size: Int) throws -> TvResponse {
        let empty = WatchRelayResponse(status: 200, headers: ["Content-Type": "x"], body: Data())
        let room = size - (try JSONEncoder().encode(empty).count)
        let body = Data(repeating: 0x61, count: room / 4 * 3)
        let contentType = String(repeating: "x", count: 1 + room % 4)
        let whole = WatchRelayResponse(status: 200, headers: ["Content-Type": contentType], body: body)
        XCTAssertEqual(try JSONEncoder().encode(whole).count, size, "the fixture is the size it claims")
        return TvResponse(status: 200, body: body, contentType: contentType)
    }

    func testAnEncodedReplyOfExactlyTheLinkLimitReachesTheWatchWhole() async throws {
        XCTAssertEqual(WatchRelay.maxLinkPayload, 60 * 1024)
        let response = try answer(encodingTo: WatchRelay.maxLinkPayload)

        let (_, reply) = try await phoneReply(response)

        XCTAssertEqual((reply[WatchRelay.responseKey] as? Data)?.count, WatchRelay.maxLinkPayload)
        guard case .success(let relayed) = WatchRelay.outcome(fromReply: reply) else {
            return XCTFail("expected an answer, got \(WatchRelay.outcome(fromReply: reply))")
        }
        XCTAssertEqual(relayed.body, response.body)
    }

    func testAnEncodedReplyOneByteOverTheLinkLimitIsRefusedAsTooLargeAndNothingOfItIsSent() async throws {
        let (_, reply) = try await phoneReply(try answer(encodingTo: WatchRelay.maxLinkPayload + 1))

        XCTAssertEqual(Array(reply.keys), [WatchRelay.failureKey], "no body, whole or truncated")
        XCTAssertEqual(reply[WatchRelay.failureKey] as? String, "tooLarge")
        XCTAssertEqual(WatchRelay.outcome(fromReply: reply), .failure(.tooLarge))
    }

    func testTheLinkLimitCountsTheBase64EncodingNotTheRawBody() async throws {
        let body = Data(repeating: 0x61, count: 50 * 1024)
        XCTAssertLessThan(body.count, WatchRelay.maxLinkPayload)

        let (_, reply) = try await phoneReply(TvResponse(status: 200, body: body))

        XCTAssertEqual(WatchRelay.outcome(fromReply: reply), .failure(.tooLarge))
    }

    func testAnOrdinarySnapshotReachesTheWatchUnchanged() async throws {
        let golden = try goldenWatchSnapshot()

        let (message, reply) = try await phoneReply(TvResponse(status: 200, body: golden,
                                                               contentType: "application/json"))

        XCTAssertEqual(WatchRelay.outcome(fromReply: reply),
                       .success(WatchRelayResponse(status: 200, headers: ["Content-Type": "application/json"],
                                                   body: golden)))
        XCTAssertEqual(WatchRelay.contextUpdate(message: message, reply: reply)?[WatchRelay.snapshotContextKey]
                       as? Data, golden)
    }

    func testAnAnswerOverTheForwardCapIsAlsoTooLargeToThePhonesWatch() async throws {
        let (_, reply) = try await phoneReply(TvResponse(status: 200, body: Data(count: 1_048_577)))

        XCTAssertEqual(WatchRelay.outcome(fromReply: reply), .failure(.tooLarge))
    }

    func testThePhonesOtherFailuresAreNotCalledTooLarge() async throws {
        let message = try WatchRelay.message(for: snapshotRequest())
        let cases: [([String: Any], ServerPin?, FakeTvTransport, WatchRelayFailure)] = [
            (["relay": Data("junk".utf8)], pin, FakeTvTransport([]), .refused),
            (message, nil, FakeTvTransport([]), .notPaired),
            (message, pin, FakeTvTransport([.fail(.keyChanged)]), .keyChanged),
            (message, pin, FakeTvTransport([.fail(.unreachable)]), .unreachable),
        ]
        for (sent, pin, transport, failure) in cases {
            let reply = WatchRelay.fittingLink(
                await WatchRelay.forward(message: sent, server: server, pin: pin, transport: transport))

            XCTAssertEqual(WatchRelay.outcome(fromReply: reply), .failure(failure), "\(failure)")
        }
    }

    func testATooLargeSnapshotIsSaidInTheApplicationContext() throws {
        let message = try WatchRelay.message(for: snapshotRequest())

        let update = try XCTUnwrap(WatchRelay.contextUpdate(message: message,
                                                            reply: WatchRelay.reply(failure: .tooLarge)))

        XCTAssertEqual(Array(update.keys), [WatchRelay.failureKey])
        XCTAssertEqual(update[WatchRelay.failureKey] as? String, "tooLarge")
    }

    func testATooLargePairAnswerNeverTouchesTheApplicationContext() throws {
        let message = try WatchRelay.message(for: pairRequest())

        XCTAssertNil(WatchRelay.contextUpdate(message: message, reply: WatchRelay.reply(failure: .tooLarge)))
    }

    // MARK: - Header values

    func testAHeaderValueWithCRLFOrNULIsRefusedOnBothPaths() {
        // "\r\n" is a single Swift Character, so a per-Character search for "\r" or "\n" misses it.
        for value in ["a\rb", "a\nb", "a\u{0}b", "a\r\nb", "application/json\r\n",
                      "a\r\nAuthorization: Bearer x"] {
            for name in ["Content-Type", "accept"] {
                assertRefused(pairRequest(headers: [name: value]), .header(name))
                assertRefused(snapshotRequest(headers: [name: value]), .header(name))
            }
            assertRefused(snapshotRequest(headers: ["AUTHORIZATION": value]), .header("AUTHORIZATION"))
        }
    }

    func testAHostileHeaderValueNeverReachesTheNetwork() async throws {
        let transport = FakeTvTransport([.ok(Data("{}".utf8))])
        let hostile = snapshotRequest(headers: ["Authorization": "Bearer t\r\nOrigin: x"])
        let message: [String: Any] = [WatchRelay.requestKey: try JSONEncoder().encode(hostile)]

        let reply = await WatchRelay.forward(message: message, server: server, pin: pin, transport: transport)

        XCTAssertEqual(WatchRelay.outcome(fromReply: reply), .failure(.refused))
        XCTAssertTrue(transport.requests.isEmpty)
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
