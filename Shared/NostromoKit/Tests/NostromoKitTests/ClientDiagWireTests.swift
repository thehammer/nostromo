// ClientDiagWireTests — the frames of the iPhone-to-Mac diagnostics share against the golden fixtures in
// `tests/fixtures/client_diag/` (the same files the Rust daemon reads), and the outbound policy for the verb.

import XCTest
@testable import NostromoKit

final class ClientDiagWireTests: XCTestCase {
    private static func fixtureURL(_ file: String, from filePath: String = #filePath) -> URL {
        var url = URL(fileURLWithPath: filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        return url.appendingPathComponent("tests/fixtures/client_diag", isDirectory: true).appendingPathComponent(file)
    }

    private func fixture(_ file: String) throws -> Data { try Data(contentsOf: Self.fixtureURL(file)) }

    private func decode(_ json: String) -> ServerMsg { ServerMsg.decode(from: Data(json.utf8)) }

    private func outcome(of json: String) -> DiagReportOutcome? {
        if case .clientDiagnosticsResult(_, let o) = decode(json) { return o }
        return nil
    }

    func testTheReportFrameIsByteEqualToTheGoldenFixture() throws {
        let report = ClientDiagnosticsReport(seq: 7, snapshot: DiagSnapshotGoldenTests.fullSnapshot())
        XCTAssertEqual(String(decoding: report.encodedJSON(), as: UTF8.self),
                       String(decoding: try fixture("client-diagnostics-report.json"), as: UTF8.self))
    }

    func testTheResultFixtureDecodesAsStoredForSeq7() throws {
        let msg = ServerMsg.decode(from: try fixture("client-diagnostics-result.json"))
        guard case .clientDiagnosticsResult(let seq, let outcome) = msg else {
            return XCTFail("expected clientDiagnosticsResult, got \(msg)")
        }
        XCTAssertEqual(seq, 7)
        XCTAssertEqual(outcome, .stored)
    }

    func testEveryKnownOutcomeDecodes() {
        let expected: [(String, DiagReportOutcome)] = [
            ("stored", .stored), ("rate_limited", .rateLimited), ("oversize", .oversize),
            ("invalid", .invalid), ("unsupported_schema", .unsupportedSchema), ("not_allowed", .notAllowed),
        ]
        for (word, want) in expected {
            XCTAssertEqual(outcome(of: #"{"type":"client_diagnostics_result","seq":3,"outcome":"\#(word)"}"#), want, word)
        }
    }

    func testAnOutcomeThisBuildDoesNotKnowIsUnknownNotADroppedFrame() {
        let msg = decode(#"{"type":"client_diagnostics_result","seq":9,"outcome":"from_a_newer_daemon"}"#)
        guard case .clientDiagnosticsResult(let seq, let outcome) = msg else {
            return XCTFail("expected clientDiagnosticsResult, got \(msg)")
        }
        XCTAssertEqual(seq, 9)
        XCTAssertEqual(outcome, .unknown)
    }

    func testTheReportVerbIsAPairedDeviceVerbAndNotOneOfTheDaemonsThirteen() {
        XCTAssertTrue(OutboundPolicy.pairedDeviceTypes.contains("client_diagnostics_report"))
        XCTAssertFalse(OutboundPolicy.allowedTypes.contains("client_diagnostics_report"))
        XCTAssertTrue(OutboundPolicy.allows(type: "client_diagnostics_report"))
    }

    @MainActor
    func testTheSocketEncodesTheReportToTheSameBytesTheAppShows() throws {
        let credential = DeviceCredential(token: "tok", deviceId: "dev-1", serverId: "srv-1", name: "Test Phone")
        let client = WebSocketClient(host: "127.0.0.1", port: 1, credential: credential,
                                     probe: FakeLocalNetworkProbe())
        let report = ClientDiagnosticsReport(seq: 7, snapshot: DiagSnapshotGoldenTests.fullSnapshot())
        XCTAssertEqual(client.encodeForSend(report), report.encodedJSON())
    }
}
