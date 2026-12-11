// NostromoKit — ConnectionClassificationTests.swift
//
// The table that guards PRD-AC22 / W11-6: how a connection ending becomes what the app is told.
// Only the server saying "you are not paired" (an `Unauthorized` frame, or close code 4001) may
// produce `.notPaired`. A timeout, a refused connection, DNS, TLS, a dropped socket, an HTTP error
// at the upgrade, an ordinary close: all `.unreachable`, however long they last, because none of
// them says anything about the pairing. A Local Network denial is its own state.
//
// Pure tests: no socket is opened.

import XCTest
import Network
@testable import NostromoKit

final class ConnectionClassificationTests: XCTestCase {

    // MARK: - ConnectionFailure.state

    func testAnUnauthorizedFrameIsNotPairedWithTheServersReason() {
        XCTAssertEqual(ConnectionFailure.unauthorizedFrame(reason: "revoked").state, .notPaired(reason: "revoked"))
        XCTAssertEqual(ConnectionFailure.unauthorizedFrame(reason: "unknown").state, .notPaired(reason: "unknown"))
        XCTAssertEqual(ConnectionFailure.unauthorizedFrame(reason: "not_paired").state, .notPaired(reason: "not_paired"))
    }

    func testCloseCode4001IsNotPaired() {
        guard case .notPaired = ConnectionFailure.closed(code: 4001).state else {
            return XCTFail("close code 4001 must be notPaired, got \(ConnectionFailure.closed(code: 4001).state)")
        }
    }

    func testOrdinaryCloseCodesAreUnreachable() {
        for code in [1000, 1001, 1006, 1008, 1009] {
            XCTAssertEqual(ConnectionFailure.closed(code: code).state, .unreachable, "close \(code)")
        }
    }

    func testHttpErrorsAtTheUpgradeAreUnreachable() {
        for status in [401, 403, 429, 500, 502, 503] {
            XCTAssertEqual(ConnectionFailure.httpStatus(status).state, .unreachable, "HTTP \(status)")
        }
    }

    func testTransportFailuresAreUnreachable() {
        let codes: [URLError.Code] = [
            .cannotConnectToHost, .timedOut, .cannotFindHost, .dnsLookupFailed, .notConnectedToInternet,
            .networkConnectionLost, .secureConnectionFailed, .serverCertificateUntrusted, .cancelled,
        ]
        for code in codes {
            XCTAssertEqual(ConnectionFailure.transport(code).state, .unreachable, "URLError \(code.rawValue)")
        }
    }

    func testAnythingElseIsUnreachable() {
        XCTAssertEqual(ConnectionFailure.other.state, .unreachable)
    }

    func testALocalNetworkDenialIsItsOwnState() {
        XCTAssertEqual(ConnectionFailure.localNetworkDenied.state, .localNetworkDenied)
    }

    func testNothingButTheServerSayingNotPairedEverProducesNotPaired() {
        var failures: [ConnectionFailure] = [.other, .localNetworkDenied]
        failures += (0...5000).filter { $0 != 4001 }.map { ConnectionFailure.closed(code: $0) }
        failures += (100...599).map { ConnectionFailure.httpStatus($0) }
        failures += (-3000...0).map { ConnectionFailure.transport(URLError.Code(rawValue: $0)) }
        // TLS (T3): a key that changed, plaintext refused, a replaced token, a malformed address.
        failures += [.serverKeyChanged(seen: "AE18 911D FE76 FBC9"), .serverKeyChanged(seen: ""),
                     .tlsRequired, .tokenReplaced, .badAddress]

        for failure in failures {
            if case .notPaired = failure.state { XCTFail("\(failure) must not be notPaired") }
        }
    }

    // MARK: - WebSocketChannel.failure(for:closeCode:httpStatus:)

    func testCloseCode4001WinsOverAnyError() {
        let failure = WebSocketChannel.failure(for: URLError(.cannotConnectToHost), closeCode: 4001, httpStatus: nil)
        XCTAssertEqual(failure, .closed(code: 4001))
        let withTimeout = WebSocketChannel.failure(for: URLError(.timedOut), closeCode: 4001, httpStatus: 101)
        XCTAssertEqual(withTimeout, .closed(code: 4001))
    }

    func testAnHttpStatusOtherThan101IsAnHttpFailure() {
        XCTAssertEqual(WebSocketChannel.failure(for: URLError(.badServerResponse), closeCode: 0, httpStatus: 500),
                       .httpStatus(500))
        XCTAssertEqual(WebSocketChannel.failure(for: URLError(.userAuthenticationRequired), closeCode: 0, httpStatus: 401),
                       .httpStatus(401))
    }

    func testAURLErrorIsATransportFailure() {
        XCTAssertEqual(WebSocketChannel.failure(for: URLError(.cannotConnectToHost), closeCode: 0, httpStatus: nil),
                       .transport(.cannotConnectToHost))
        XCTAssertEqual(WebSocketChannel.failure(for: URLError(.timedOut), closeCode: 0, httpStatus: nil),
                       .transport(.timedOut))
    }

    func testStatus101IsNotAnHttpFailure() {
        XCTAssertEqual(WebSocketChannel.failure(for: URLError(.networkConnectionLost), closeCode: 0, httpStatus: 101),
                       .transport(.networkConnectionLost))
        XCTAssertEqual(WebSocketChannel.failure(for: NSError(domain: NSPOSIXErrorDomain, code: 57),
                                                closeCode: 0, httpStatus: 101),
                       .other)
    }

    func testAnOrdinaryCloseCodeWithANonURLErrorIsAClose() {
        XCTAssertEqual(WebSocketChannel.failure(for: NSError(domain: NSPOSIXErrorDomain, code: 57),
                                                closeCode: 1001, httpStatus: nil),
                       .closed(code: 1001))
    }

    func testAnUnexplainedErrorIsOther() {
        XCTAssertEqual(WebSocketChannel.failure(for: NSError(domain: "x", code: 1), closeCode: 0, httpStatus: nil), .other)
    }

    // MARK: - NWLocalNetworkProbe.isPolicyDenied

    func testOnlyTheDNSPolicyDeniedErrorIsALocalNetworkDenial() {
        XCTAssertTrue(NWLocalNetworkProbe.isPolicyDenied(.dns(-65570)))
        XCTAssertFalse(NWLocalNetworkProbe.isPolicyDenied(.dns(-65554)))
        XCTAssertFalse(NWLocalNetworkProbe.isPolicyDenied(.posix(.ECONNREFUSED)))
        XCTAssertFalse(NWLocalNetworkProbe.isPolicyDenied(.posix(.ETIMEDOUT)))
    }

    // MARK: - When the probe is asked

    func testADeniedProbeConvertsATransportFailureToLocalNetworkDenied() async {
        let probe = FakeLocalNetworkProbe(denied: true)
        let refined = await probe.refine(.transport(.cannotConnectToHost), host: "192.168.1.5", port: 47101)
        XCTAssertEqual(refined, .localNetworkDenied)
        XCTAssertEqual(probe.calls.count, 1)
        XCTAssertEqual(probe.calls.first?.host, "192.168.1.5")
        XCTAssertEqual(probe.calls.first?.port, 47101)
    }

    func testAProbeThatSaysNotDeniedLeavesTheFailureAlone() async {
        let probe = FakeLocalNetworkProbe(denied: false)
        let refined = await probe.refine(.transport(.timedOut), host: "h", port: 1)
        XCTAssertEqual(refined, .transport(.timedOut))
        XCTAssertEqual(probe.calls.count, 1)
    }

    func testAnswersFromTheServerAreNeitherProbedNorConverted() async {
        let answers: [ConnectionFailure] = [
            .closed(code: 4001),
            .unauthorizedFrame(reason: "revoked"),
            .httpStatus(500),
        ]
        for answer in answers {
            let probe = FakeLocalNetworkProbe(denied: true)
            let refined = await probe.refine(answer, host: "h", port: 1)
            XCTAssertEqual(refined, answer, "\(answer) must survive a denied probe")
            XCTAssertEqual(probe.calls.count, 0, "\(answer) means the server answered, so the probe is not asked")
        }
    }

    // MARK: - TLS (T3): the new failures and their states

    func testAKeyThatChangedIsServerKeyChangedNeverUnreachableOrNotPaired() {
        XCTAssertEqual(ConnectionFailure.serverKeyChanged(seen: "FC53 BDFA DBC7 6737").state,
                       .serverKeyChanged(seen: "FC53 BDFA DBC7 6737"))
        XCTAssertEqual(ConnectionFailure.serverKeyChanged(seen: "").state, .serverKeyChanged(seen: ""))
    }

    func testPlaintextRefusedIsSecureConnectionNeeded() {
        XCTAssertEqual(ConnectionFailure.tlsRequired.state, .secureConnectionNeeded)
    }

    func testAReplacedTokenIsConnectingNotAFailureOfTheLink() {
        XCTAssertEqual(ConnectionFailure.tokenReplaced.state, .connecting)
    }

    func testNoneOfTheTLSFailuresIsUnreachableOrNotPaired() {
        for failure: ConnectionFailure in [.serverKeyChanged(seen: "AB"), .serverKeyChanged(seen: ""), .tlsRequired, .tokenReplaced] {
            XCTAssertNotEqual(failure.state, .unreachable, "\(failure)")
            if case .notPaired = failure.state { XCTFail("\(failure) must not be notPaired") }
        }
    }

    func testTheCloseCodesAreTheFixtures() throws {
        let fixture = try TLSFixtures.wireJSON("rotate-refusal-reasons.json")
        let codes = try XCTUnwrap(fixture["close_codes"] as? [String: Int])
        XCTAssertEqual(ConnectionFailure.unauthorizedCloseCode, codes["unauthorized"])
        XCTAssertEqual(ConnectionFailure.tokenReplacedCloseCode, codes["token_replaced"])
    }

    // MARK: - TLS (T3): WebSocketChannel.failure(for:closeCode:httpStatus:refused:pinOutcome:)

    func testAPinMismatchIsServerKeyChangedWhateverElseWentWrong() {
        let mismatch = PinnedSessionDelegate.Outcome.mismatch(seen: "AB")
        let rows: [(Error, Int, Int?)] = [
            (URLError(.cancelled), 0, nil),
            (URLError(.secureConnectionFailed), 0, nil),
            (URLError(.serverCertificateUntrusted), 0, nil),
            (URLError(.cannotConnectToHost), 1006, nil),
            (URLError(.networkConnectionLost), 4001, nil),
            (URLError(.badServerResponse), 0, 426),
            (NSError(domain: "x", code: 1), 1001, 500),
        ]
        for (error, closeCode, status) in rows {
            XCTAssertEqual(WebSocketChannel.failure(for: error, closeCode: closeCode, httpStatus: status,
                                                    refused: nil, pinOutcome: mismatch),
                           .serverKeyChanged(seen: "AB"), "\(error) close \(closeCode) status \(String(describing: status))")
        }
    }

    func testANonP256KeyIsServerKeyChanged() {
        let failure = WebSocketChannel.failure(for: URLError(.cancelled), closeCode: 0, httpStatus: nil,
                                               refused: nil, pinOutcome: .notP256)
        guard case .serverKeyChanged = failure else { return XCTFail("a non-P-256 key is a changed key, got \(failure)") }
        XCTAssertEqual(failure.state.isServerKeyChanged, true)
    }

    func testHTTP426WithTheRefusedHeaderIsTLSRequired() {
        XCTAssertEqual(WebSocketChannel.failure(for: URLError(.badServerResponse), closeCode: 0, httpStatus: 426,
                                                refused: "tls_required", pinOutcome: nil),
                       .tlsRequired)
    }

    func testHTTP426WithoutTheHeaderIsTLSRequired() {
        XCTAssertEqual(WebSocketChannel.failure(for: URLError(.badServerResponse), closeCode: 0, httpStatus: 426,
                                                refused: nil, pinOutcome: nil),
                       .tlsRequired)
    }

    func testTheRefusedHeaderWithAnotherStatusIsTLSRequired() {
        for status in [400, 403, 500] {
            XCTAssertEqual(WebSocketChannel.failure(for: URLError(.badServerResponse), closeCode: 0, httpStatus: status,
                                                    refused: "tls_required", pinOutcome: nil),
                           .tlsRequired, "HTTP \(status)")
        }
    }

    func testTheHTTP426FixtureNamesTheHeaderAndValueTheClientReads() throws {
        let text = String(decoding: try TLSFixtures.wireData("http-426-tls-required.txt"), as: UTF8.self)
        XCTAssertTrue(text.hasPrefix("HTTP/1.1 426 "), text)
        XCTAssertTrue(text.contains("\(ConnectionFailure.refusedHeader): \(ConnectionFailure.tlsRequiredReason)"), text)
    }

    func testCloseCode4002IsTokenReplaced() {
        XCTAssertEqual(WebSocketChannel.failure(for: URLError(.networkConnectionLost), closeCode: 4002, httpStatus: nil,
                                                refused: nil, pinOutcome: nil),
                       .tokenReplaced)
        XCTAssertEqual(WebSocketChannel.failure(for: NSError(domain: "x", code: 1), closeCode: 4002, httpStatus: 101,
                                                refused: nil, pinOutcome: .matched),
                       .tokenReplaced)
    }

    func testASilentCloseDuringTheHandshakeIsUnreachableNotAKeyChange() {
        // A primary with no TLS identity closes the handshake silently: no key was seen, nothing answered.
        for code in [URLError.Code.secureConnectionFailed, .networkConnectionLost] {
            for outcome in [nil, PinnedSessionDelegate.Outcome.matched] {
                let failure = WebSocketChannel.failure(for: URLError(code), closeCode: 0, httpStatus: nil,
                                                       refused: nil, pinOutcome: outcome)
                XCTAssertEqual(failure, .transport(code), "\(code.rawValue) \(String(describing: outcome))")
                XCTAssertEqual(failure.state, .unreachable)
            }
        }
    }

    func testAMatchedKeyLeavesTheOtherAnswersAsTheyWere() {
        XCTAssertEqual(WebSocketChannel.failure(for: URLError(.networkConnectionLost), closeCode: 4001, httpStatus: nil,
                                                refused: nil, pinOutcome: .matched),
                       .closed(code: 4001))
        XCTAssertEqual(WebSocketChannel.failure(for: URLError(.badServerResponse), closeCode: 0, httpStatus: 500,
                                                refused: nil, pinOutcome: .matched),
                       .httpStatus(500))
    }

    func testTheTLSAnswersFromTheServerAreNeitherProbedNorConverted() async {
        for answer: ConnectionFailure in [.serverKeyChanged(seen: "AB"), .tlsRequired, .tokenReplaced] {
            let probe = FakeLocalNetworkProbe(denied: true)
            let refined = await probe.refine(answer, host: "h", port: 1)
            XCTAssertEqual(refined, answer, "\(answer) must survive a denied probe")
            XCTAssertEqual(probe.calls.count, 0)
        }
    }
}

private extension ConnectionState {
    var isServerKeyChanged: Bool {
        if case .serverKeyChanged = self { return true }
        return false
    }
}
