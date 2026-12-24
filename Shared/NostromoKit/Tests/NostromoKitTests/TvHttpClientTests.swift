// NostromoKit — TvHttpClientTests.swift
//
// The Apple TV's only way to talk to the primary (docs/device-tv.md T1):
//   - the real transport's request: an HTTPS POST of JSON, `Connection: close`, NEVER an `Origin` header
//     (the primary answers `403 origin`) and no cookies, `Authorization: Bearer` only when a token is given;
//   - T1's error statuses, mapped to `TvApiError`;
//   - the client: a 200 decodes, anything else throws the mapped error, a key problem on the connection
//     becomes the matching error, and the captured key of a first contact is handed back.
// The URLRequest is built by `TvURLSessionTransport.makeRequest` and inspected without a socket.

import XCTest
@testable import NostromoKit

final class TvHttpClientTests: XCTestCase {

    private let server = TvServer(host: "kobe.local", port: 47200)
    private let body = Data(#"{"name":"Living Room TV"}"#.utf8)

    private func request(server: TvServer? = nil, path: String = "/v1/tv/pair/start", bearer: String? = nil,
                         pin: TvPinMode = .captureFirstUse) -> TvRequest {
        TvRequest(server: server ?? self.server, path: path, body: body, bearer: bearer, pin: pin)
    }

    // MARK: - The request on the wire

    func testTheRequestIsAnHTTPSJSONPostToTheDeviceListener() throws {
        let urlRequest = try XCTUnwrap(TvURLSessionTransport.makeRequest(request()))

        XCTAssertEqual(urlRequest.httpMethod, "POST")
        let url = try XCTUnwrap(urlRequest.url)
        XCTAssertEqual(url.scheme, "https")
        XCTAssertEqual(url.host, "kobe.local")
        XCTAssertEqual(url.port, 47200)
        XCTAssertEqual(url.path, "/v1/tv/pair/start")
        XCTAssertEqual(urlRequest.value(forHTTPHeaderField: "Content-Type"), "application/json")
        XCTAssertEqual(urlRequest.httpBody, body)
    }

    func testTheRequestAsksTheServerToCloseTheConnection() throws {
        let urlRequest = try XCTUnwrap(TvURLSessionTransport.makeRequest(request()))
        XCTAssertEqual(urlRequest.value(forHTTPHeaderField: "Connection"), "close")
    }

    func testTheRequestNeverCarriesAnOriginHeaderOrCookies() throws {
        for bearer in [nil, "tv-token"] {
            let urlRequest = try XCTUnwrap(TvURLSessionTransport.makeRequest(request(bearer: bearer)))
            XCTAssertNil(urlRequest.value(forHTTPHeaderField: "Origin"), "an Origin header is a 403 on the primary")
            let names = (urlRequest.allHTTPHeaderFields ?? [:]).keys.map { $0.lowercased() }
            XCTAssertFalse(names.contains("origin"))
            XCTAssertFalse(names.contains("cookie"))
            XCTAssertFalse(urlRequest.httpShouldHandleCookies)
        }
    }

    func testTheBearerIsSentOnlyWhenOneIsGiven() throws {
        let without = try XCTUnwrap(TvURLSessionTransport.makeRequest(request(bearer: nil)))
        XCTAssertNil(without.value(forHTTPHeaderField: "Authorization"), "the pairing routes carry no token")

        let with = try XCTUnwrap(TvURLSessionTransport.makeRequest(request(path: "/v1/tv/unpair", bearer: "tv-token")))
        XCTAssertEqual(with.value(forHTTPHeaderField: "Authorization"), "Bearer tv-token")
    }

    func testAnIPv6HostKeepsItsBracketsAndAnUnusableHostMakesNoRequest() throws {
        let v6 = try XCTUnwrap(TvURLSessionTransport.makeRequest(request(server: TvServer(host: "::1", port: 47200))))
        XCTAssertEqual(v6.url?.absoluteString, "https://[::1]:47200/v1/tv/pair/start")
        XCTAssertNil(TvURLSessionTransport.makeRequest(request(server: TvServer(host: "", port: 47200))))
    }

    // MARK: - Error statuses (T1)

    func testStatusesMapToTheErrorsT1Names() {
        func error(_ status: Int, _ code: String? = nil, retryAfter: Int? = nil) -> TvApiError {
            TvApiError.from(status: status, body: code.map(TvFixtures.errorBody) ?? Data(), retryAfter: retryAfter)
        }

        XCTAssertEqual(error(400, "invalid"), .invalid)
        XCTAssertEqual(error(400, "malformed"), .malformed)
        XCTAssertEqual(error(400), .malformed, "a 400 with no recognised code is malformed")
        XCTAssertEqual(error(401, "revoked"), .revoked)
        XCTAssertEqual(error(401, "unknown"), .unknown)
        XCTAssertEqual(error(401), .unknown)
        XCTAssertEqual(error(403, "origin"), .origin)
        XCTAssertEqual(error(403, "not_a_tv"), .notATv)
        XCTAssertEqual(error(404), .notFound)
        XCTAssertEqual(error(405), .methodNotAllowed)
        XCTAssertEqual(error(410, "expired"), .expired)
        XCTAssertEqual(error(426, "tls_required"), .tlsRequired)
        XCTAssertEqual(error(500), .unexpected(status: 500))
        XCTAssertEqual(error(500, "boom"), .unexpected(status: 500))
    }

    func testARateLimitCarriesRetryAfterWithAMinimumOfOneSecond() {
        func limited(_ retryAfter: Int?) -> TvApiError {
            TvApiError.from(status: 429, body: TvFixtures.errorBody("rate_limited"), retryAfter: retryAfter)
        }
        XCTAssertEqual(limited(42), .rateLimited(retryAfter: 42))
        XCTAssertEqual(limited(nil), .rateLimited(retryAfter: 1))
        XCTAssertEqual(limited(0), .rateLimited(retryAfter: 1))
        XCTAssertEqual(limited(-5), .rateLimited(retryAfter: 1))
    }

    // MARK: - The client

    func testA200IsDecodedAndTheCapturedKeyIsHandedBack() async throws {
        let pin = try TLSFixtures.vectorPin()
        let transport = FakeTvTransport([.ok(try TvFixtures.data(TvFixtures.pairStart), captured: pin)])

        let (answer, captured) = try await TvHttpClient(transport: transport)
            .post("/v1/tv/pair/start", TvPairStartRequest(name: "Living Room TV"), to: server,
                  pin: .captureFirstUse, as: TvPairStartResponse.self)

        XCTAssertEqual(answer.code, "123456")
        XCTAssertEqual(answer.requestId, "pair_abcdefghij")
        XCTAssertEqual(captured, pin)
    }

    func testNoKeyIsReportedWhenTheTransportCapturedNone() async throws {
        let transport = FakeTvTransport([.ok(TvFixtures.pollPending)])

        let (_, captured) = try await TvHttpClient(transport: transport)
            .post("/v1/tv/pair/poll", TvPairPollRequest(requestId: "r", pollSecret: "s"), to: server,
                  pin: .pinned(try TLSFixtures.vectorPin()), as: TvPairPollResponse.self)

        XCTAssertNil(captured)
    }

    func testANon200ThrowsTheMappedError() async throws {
        let cases: [(FakeTvTransport.Step, TvApiError)] = [
            (.status(410, "expired"), .expired),
            (.status(401, "revoked"), .revoked),
            (.status(403, "origin"), .origin),
            (.status(404), .notFound),
            (.status(429, retryAfter: 9), .rateLimited(retryAfter: 9)),
            (.status(500), .unexpected(status: 500)),
        ]
        for (step, expected) in cases {
            let client = TvHttpClient(transport: FakeTvTransport([step]))
            await assertThrowsTvError(expected) {
                try await client.post("/v1/tv/pair/poll", TvEmpty(), to: self.server,
                                      pin: .captureFirstUse, as: TvEmpty.self)
            }
        }
    }

    func testA200ThatIsNotWhatTheRouteReturnsIsUnexpected() async throws {
        for body in [Data("not json".utf8), TvFixtures.empty, Data()] {
            let client = TvHttpClient(transport: FakeTvTransport([.ok(body)]))
            await assertThrowsTvError(.unexpected(status: 200)) {
                try await client.post("/v1/tv/pair/start", TvEmpty(), to: self.server,
                                      pin: .captureFirstUse, as: TvPairStartResponse.self)
            }
        }
    }

    func testConnectionFailuresBecomeTheMatchingErrors() async throws {
        let cases: [(TvTransportError, TvApiError)] = [
            (.keyChanged, .keyChanged), (.notP256, .notP256), (.unreachable, .unreachable),
        ]
        for (failure, expected) in cases {
            let client = TvHttpClient(transport: FakeTvTransport([.fail(failure)]))
            await assertThrowsTvError(expected) {
                try await client.post("/v1/tv/pair/start", TvEmpty(), to: self.server,
                                      pin: .captureFirstUse, as: TvPairStartResponse.self)
            }
        }
    }

    func testTheTransportSeesTheRouteServerBodyAndPinMode() async throws {
        let pin = try TLSFixtures.vectorPin()
        let transport = FakeTvTransport([.ok(TvFixtures.empty)])

        _ = try await TvHttpClient(transport: transport)
            .post("/v1/tv/unpair", TvEmpty(), to: server, bearer: "tv-token", pin: .pinned(pin), as: TvEmpty.self)

        let sent = try XCTUnwrap(transport.requests.first)
        XCTAssertEqual(transport.requests.count, 1)
        XCTAssertEqual(sent.path, "/v1/tv/unpair")
        XCTAssertEqual(sent.server, server)
        XCTAssertEqual(sent.pin, .pinned(pin))
        XCTAssertEqual(try tvBodyObject(sent.body).count, 0)
    }

    func testTheBearerReachesTheTransportExactlyWhenOneIsGiven() async throws {
        let transport = FakeTvTransport([.ok(TvFixtures.empty), .ok(TvFixtures.empty)])
        let client = TvHttpClient(transport: transport)

        _ = try await client.post("/v1/tv/pair/poll", TvEmpty(), to: server, pin: .captureFirstUse, as: TvEmpty.self)
        _ = try await client.post("/v1/tv/unpair", TvEmpty(), to: server, bearer: "tv-token",
                                  pin: .captureFirstUse, as: TvEmpty.self)

        XCTAssertEqual(transport.requests.map(\.bearer), [nil, "tv-token"])
    }

    func testTheBodyIsTheJSONOfWhatWasPosted() async throws {
        let transport = FakeTvTransport([.ok(TvFixtures.pollPending)])

        _ = try await TvHttpClient(transport: transport)
            .post("/v1/tv/pair/poll", TvPairPollRequest(requestId: "pair_abcdefghij", pollSecret: "secret"), to: server,
                  pin: .captureFirstUse, as: TvPairPollResponse.self)

        let object = try tvBodyObject(try XCTUnwrap(transport.requests.first).body)
        XCTAssertEqual(object["request_id"] as? String, "pair_abcdefghij")
        XCTAssertEqual(object["poll_secret"] as? String, "secret")
        XCTAssertEqual(object.count, 2)
    }
}
