// NostromoKit — WatchPairingWireTests.swift
//
// The two frames the primary sends a phone that asked to add a watch decode to what the phone needs, from
// the daemon's goldens: `device_watch_pairing` (the code and its expiry) and `device_pair_outcome`.

import XCTest
@testable import NostromoKit

final class WatchPairingWireTests: XCTestCase {

    private func repoFile(_ path: String, from filePath: String = #filePath) throws -> Data {
        var url = URL(fileURLWithPath: filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        url = url.appendingPathComponent(path)
        guard FileManager.default.fileExists(atPath: url.path) else {
            XCTFail("fixture not found at \(url.path)")
            throw ActFixtureError.missing
        }
        return try Data(contentsOf: url)
    }

    func testTheWatchPairingFrameDecodesWithEveryField() throws {
        let msg = ServerMsg.decode(from: try repoFile("tests/fixtures/watch/server-device-watch-pairing.json"))

        guard case .deviceWatchPairing(let pairing) = msg else { return XCTFail("decoded as \(msg)") }
        XCTAssertEqual(pairing.requestId, "3f1c2a3e-8b4d-4e5f-9a6b-7c8d9e0f1a2b")
        XCTAssertEqual(pairing.code, "483920")
        XCTAssertEqual(pairing.expiresAtMs, 1_733_400_301_000)
        XCTAssertEqual(pairing.addresses, ["tokyo.example", "192.168.1.20", "fd00::5"])
        XCTAssertEqual(pairing.port, 47101)
        XCTAssertNil(pairing.pin)
    }

    func testAWatchPairingFrameWithoutACodeIsUnknownNotHalfDecoded() {
        let json = #"{"type":"device_watch_pairing","request_id":"r","expires_at_ms":1,"port":1}"#

        XCTAssertTrue(actIsUnknown(ServerMsg.decode(from: Data(json.utf8))))
    }

    func testEachPairOutcomeGoldenDecodes() throws {
        let cases: [(String, PairOutcome)] = [
            ("paired", .paired), ("expired", .expired), ("cancelled", .cancelled),
            ("locked-out", .lockedOut), ("connection-lost", .connectionLost), ("failed", .failed),
        ]
        for (file, expected) in cases {
            let msg = ServerMsg.decode(from: try repoFile("tests/fixtures/device-admin/frame-device-pair-outcome-\(file).json"))
            guard case .devicePairOutcome(let outcome) = msg else { return XCTFail("\(file) decoded as \(msg)") }
            XCTAssertEqual(outcome.outcome, expected, file)
            XCTAssertEqual(outcome.pairingId, "p1", file)
        }
    }

    func testThePairedOutcomeCarriesTheNameAndKind() throws {
        let msg = ServerMsg.decode(from: try repoFile("tests/fixtures/device-admin/frame-device-pair-outcome-paired.json"))

        guard case .devicePairOutcome(let outcome) = msg else { return XCTFail("decoded as \(msg)") }
        XCTAssertEqual(outcome.name, "Ada's iPhone")
        XCTAssertEqual(outcome.kind, "iphone")
    }

    func testAnOutcomeWordThePhoneDoesNotKnowIsUnknownNotAnError() {
        let json = #"{"type":"device_pair_outcome","pairing_id":"p1","outcome":"from_the_future"}"#

        guard case .devicePairOutcome(let outcome) = ServerMsg.decode(from: Data(json.utf8)) else {
            return XCTFail("still a pair outcome")
        }
        XCTAssertEqual(outcome.outcome, .unknown)
        XCTAssertNil(outcome.kind)
    }
}
