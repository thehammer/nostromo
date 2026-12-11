// NostromoKit — ServerKeyProbeTests.swift
//
// Reading the primary's key before anything is sent (TL3, typed pairing and Compare server key). The
// probe's answer depends only on the key the TLS handshake showed; the HTTP response (if any) is never
// read as success. A server that closes the handshake or answers in plaintext "doesn't offer a secure
// connection yet". The live tests use raw TCP listeners on loopback that record every byte: the probe
// must never send plaintext HTTP (a "GET", a header, a token) to them.

import XCTest
@testable import NostromoKit

final class ServerKeyProbeTests: XCTestCase {

    private var recorders: [RawTCPRecorder] = []

    override func tearDown() async throws {
        for recorder in recorders { recorder.stop() }
        recorders = []
        try await super.tearDown()
    }

    private func pin() throws -> ServerPin { try TLSFixtures.vectorPin() }

    // MARK: - result(outcome:error:)

    func testASeenKeyIsTheAnswerWhateverTheTaskEndedWith() throws {
        let seen = try pin()
        let errors: [Error?] = [nil, URLError(.cancelled), URLError(.secureConnectionFailed), URLError(.timedOut),
                                URLError(.cannotConnectToHost), NSError(domain: "x", code: 1)]
        for error in errors {
            XCTAssertEqual(ServerKeyProbe.result(outcome: .probed(seen), error: error), .success(seen),
                           String(describing: error))
        }
    }

    func testAHandshakeThatEndedBeforeAKeyIsNoTLS() {
        let errors: [Error?] = [URLError(.secureConnectionFailed), URLError(.networkConnectionLost),
                                URLError(.cannotParseResponse), NSError(domain: "x", code: 1), nil]
        for error in errors {
            XCTAssertEqual(ServerKeyProbe.result(outcome: nil, error: error), .failure(.noTLS), String(describing: error))
        }
    }

    func testNothingAnsweringIsUnreachable() {
        for code in [URLError.Code.cannotConnectToHost, .timedOut] {
            XCTAssertEqual(ServerKeyProbe.result(outcome: nil, error: URLError(code)), .failure(.unreachable),
                           "\(code.rawValue)")
        }
    }

    func testAKeyThatIsNotP256IsNotP256() {
        XCTAssertEqual(ServerKeyProbe.result(outcome: .notP256, error: URLError(.cancelled)), .failure(.notP256))
    }

    func testAProbeOutcomeOtherThanProbedIsNeverAKey() {
        for outcome: PinnedSessionDelegate.Outcome in [.matched, .mismatch(seen: "AB")] {
            if case .success = ServerKeyProbe.result(outcome: outcome, error: nil) {
                XCTFail("\(outcome) is not a key read by a probe")
            }
        }
    }

    // MARK: - Live, against raw TCP listeners

    private func probe() -> ServerKeyProbe {
        ServerKeyProbe(timeout: 5, localNetwork: FakeLocalNetworkProbe(denied: false))
    }

    private func assertNoPlaintextRequest(_ recorder: RawTCPRecorder, file: StaticString = #filePath, line: UInt = #line) {
        for bytes in recorder.received where !bytes.isEmpty {
            XCTAssertEqual(bytes.first, 0x16, "the first byte is a TLS handshake record, never plaintext",
                           file: file, line: line)
            let text = String(decoding: bytes, as: UTF8.self)
            for word in ["GET ", "HTTP/1.1", "Authorization", "Bearer", "tls-probe"] {
                XCTAssertFalse(text.contains(word), "\"\(word)\" went over the wire in clear", file: file, line: line)
            }
        }
    }

    func testAServerThatClosesTheHandshakeIsNoTLSAndGetsNoRequest() async throws {
        let recorder = try await RawTCPRecorder.start()
        recorders.append(recorder)

        let result = await probe().probe(host: "127.0.0.1", port: recorder.port)

        XCTAssertEqual(result, .failure(.noTLS))
        XCTAssertGreaterThanOrEqual(recorder.acceptedCount, 1, "the probe did connect")
        assertNoPlaintextRequest(recorder)
    }

    func testAServerThatClosesAtOnceIsNoTLS() async throws {
        let recorder = try await RawTCPRecorder.start(closeAtOnce: true)
        recorders.append(recorder)

        let result = await probe().probe(host: "127.0.0.1", port: recorder.port)

        XCTAssertEqual(result, .failure(.noTLS))
    }

    func testAServerThatAnswersInPlaintextIsNoTLSNotSuccess() async throws {
        let reply = Data("HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".utf8)
        let recorder = try await RawTCPRecorder.start(reply: reply)
        recorders.append(recorder)

        let result = await probe().probe(host: "127.0.0.1", port: recorder.port)

        XCTAssertEqual(result, .failure(.noTLS), "a plaintext 200 says nothing about a key")
        assertNoPlaintextRequest(recorder)
    }

    func testNothingListeningIsUnreachable() async throws {
        let port = try await TestWebSocketServer.unusedPort()
        let result = await probe().probe(host: "127.0.0.1", port: port)
        XCTAssertEqual(result, .failure(.unreachable))
    }

    func testALocalNetworkDenialIsItsOwnFailure() async throws {
        let port = try await TestWebSocketServer.unusedPort()
        let denied = ServerKeyProbe(timeout: 5, localNetwork: FakeLocalNetworkProbe(denied: true))
        let result = await denied.probe(host: "127.0.0.1", port: port)
        XCTAssertEqual(result, .failure(.localNetworkDenied))
    }

    func testAnUnusableHostIsABadAddressAndNothingIsOpened() async {
        for host in ["", "   "] {
            let result = await probe().probe(host: host, port: 47101)
            XCTAssertEqual(result, .failure(.badAddress), "\"\(host)\"")
        }
    }
}
