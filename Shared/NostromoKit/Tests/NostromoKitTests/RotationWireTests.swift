// NostromoKit — RotationWireTests.swift
//
// Securing a device's token (T3) on the wire, against T1's fixtures (`tests/fixtures/tls/`): the
// `device_rotate_token` request (proof only when given), the `device_token_rotated` answer, every
// `device_admin_error` reason, the close codes, and the bytes the Act key signs for a rotation (with
// the vector's signature verified by CryptoKit). If the daemon's wire changes, its Rust tests fail
// first and these follow.

import XCTest
import CryptoKit
@testable import NostromoKit

final class RotationWireTests: XCTestCase {

    private func encoded<T: Encodable>(_ value: T) throws -> NSDictionary {
        try tlsJSONObject(try JSONEncoder().encode(value))
    }

    // MARK: - device_rotate_token

    func testARotateRequestWithoutAProofIsTheFixtureAndHasNoProofKey() throws {
        let request = ClientDeviceRotateToken(requestId: "r1", code: "123456", proof: nil)
        let wire = try encoded(request)
        XCTAssertEqual(wire, try tlsJSONObject(TLSFixtures.wireData("client-device-rotate-token.json")))
        XCTAssertNil(wire["proof"], "a View-only device sends no proof key at all (not null)")
    }

    func testARotateRequestWithAProofIsTheFixture() throws {
        let fixture = try TLSFixtures.wireJSON("client-device-rotate-token-with-proof.json")
        let request = ClientDeviceRotateToken(requestId: "r1", code: "123456",
                                              proof: try TLSFixtures.string(fixture, "proof"))
        XCTAssertEqual(try encoded(request),
                       try tlsJSONObject(TLSFixtures.wireData("client-device-rotate-token-with-proof.json")))
    }

    func testTheCodeNeverAppearsWhenARotateRequestIsPrinted() {
        let code = "918273"
        let request = ClientDeviceRotateToken(requestId: "r1", code: code, proof: "MEYCIQ-proof")
        var dumped = ""
        dump(request, to: &dumped)
        for text in ["\(request)", String(describing: request), String(reflecting: request), dumped,
                     "\([request])", String(reflecting: [request])] {
            XCTAssertFalse(text.contains(code), "The code leaked into: \(text)")
        }
    }

    // MARK: - device_token_rotated

    func testDeviceTokenRotatedDecodesWithItsRequestIdAndToken() throws {
        let data = try TLSFixtures.wireData("server-device-token-rotated.json")
        let fixture = try TLSFixtures.wireJSON("server-device-token-rotated.json")
        let token = try TLSFixtures.string(fixture, "token")
        let msg = ServerMsg.decode(from: data)
        guard case .deviceTokenRotated(let requestId, let secret) = msg else {
            return XCTFail("expected deviceTokenRotated, got \(msg)")
        }
        XCTAssertEqual(requestId, "r1")
        XCTAssertEqual(secret.value, token)

        var dumped = ""
        dump(msg, to: &dumped)
        for text in ["\(msg)", String(reflecting: msg), dumped] {
            XCTAssertFalse(text.contains(token), "The new token leaked into: \(text.prefix(120))")
        }
    }

    func testADeviceTokenRotatedWithoutATokenIsNotARotation() {
        for json in [#"{"type":"device_token_rotated","request_id":"r1"}"#,
                     #"{"type":"device_token_rotated","request_id":"r1","token":""}"#] {
            if case .deviceTokenRotated = ServerMsg.decode(from: Data(json.utf8)) {
                XCTFail("\(json) carries no token")
            }
        }
    }

    // MARK: - device_admin_error

    func testEveryRefusalReasonInTheFixtureDecodesToItsOwnCase() throws {
        for reason in try TLSFixtures.refusalReasons() {
            let json = #"{"type":"device_admin_error","request_id":"r1","reason":"\#(reason)"}"#
            let msg = ServerMsg.decode(from: Data(json.utf8))
            guard case .deviceAdminError(let requestId, let refusal) = msg else {
                XCTFail("\(reason): expected deviceAdminError, got \(msg)"); continue
            }
            XCTAssertEqual(requestId, "r1", reason)
            XCTAssertEqual(refusal.rawValue, reason)
        }
    }

    func testTheFixturesExampleDecodes() throws {
        let fixture = try TLSFixtures.wireJSON("rotate-refusal-reasons.json")
        let example = try JSONSerialization.data(withJSONObject: try XCTUnwrap(fixture["example"]))
        guard case .deviceAdminError(let requestId, let refusal) = ServerMsg.decode(from: example) else {
            return XCTFail("the example is a device_admin_error")
        }
        XCTAssertEqual(requestId, "r1")
        XCTAssertEqual(refusal, .tokenNotCurrent)
    }

    func testAnUnknownOrMissingReasonIsNotPermitted() {
        for json in [#"{"type":"device_admin_error","request_id":"r1","reason":"something_new"}"#,
                     #"{"type":"device_admin_error","request_id":"r1"}"#,
                     #"{"type":"device_admin_error","request_id":"r1","reason":42}"#] {
            guard case .deviceAdminError(_, let refusal) = ServerMsg.decode(from: Data(json.utf8)) else {
                XCTFail("\(json) is a device_admin_error"); continue
            }
            XCTAssertEqual(refusal, .notPermitted, json)
        }
    }

    func testTheRefusalCasesAreExactlyTheFixturesReasons() throws {
        XCTAssertEqual(Set(DeviceAdminRefusal.allCases.map(\.rawValue)), Set(try TLSFixtures.refusalReasons()))
    }

    // MARK: - Close codes

    func testTheCloseCodesAreTheFixtures() throws {
        let codes = try XCTUnwrap(TLSFixtures.wireJSON("rotate-refusal-reasons.json")["close_codes"] as? [String: Int])
        XCTAssertEqual(ConnectionFailure.unauthorizedCloseCode, 4001)
        XCTAssertEqual(ConnectionFailure.tokenReplacedCloseCode, 4002)
        XCTAssertEqual(codes["unauthorized"], ConnectionFailure.unauthorizedCloseCode)
        XCTAssertEqual(codes["token_replaced"], ConnectionFailure.tokenReplacedCloseCode)
    }

    // MARK: - The bytes the Act key signs

    private func proofVector() throws -> [String: Any] { try TLSFixtures.wireJSON("rotate-proof-vector.json") }

    private func vectorBytes() throws -> Data {
        let v = try proofVector()
        let pin = try XCTUnwrap(ServerPin(try TLSFixtures.string(v, "server_pin")))
        return try ActProof.rotateBytes(deviceId: try TLSFixtures.string(v, "device_id"),
                                        requestId: try TLSFixtures.string(v, "request_id"), serverPin: pin)
    }

    func testTheRotateBytesAreTheVectors() throws {
        let v = try proofVector()
        let bytes = try vectorBytes()
        XCTAssertEqual(bytes, tlsHexData(try TLSFixtures.string(v, "rotate_bytes_hex")))
        XCTAssertEqual(String(decoding: bytes, as: UTF8.self), try TLSFixtures.string(v, "rotate_bytes_utf8"))
    }

    func testTheVectorsSignatureVerifiesOverTheRotateBytes() throws {
        // The vector's signature is high-S on purpose: the daemon accepts it, so must the device's check.
        let v = try proofVector()
        let key = try P256.Signing.PublicKey(x963Representation: tlsHexData(try TLSFixtures.string(v, "public_key_x963_hex")))
        let der = try XCTUnwrap(tlsBase64URLDecoded(try TLSFixtures.string(v, "signature_der_b64url")))
        let signature = try P256.Signing.ECDSASignature(derRepresentation: der)
        XCTAssertTrue(key.isValidSignature(signature, for: try vectorBytes()),
                      "CryptoKit must verify the vector's (high-S) signature over rotateBytes")
    }

    func testTheSignatureDoesNotVerifyOverOtherBytes() throws {
        let v = try proofVector()
        let key = try P256.Signing.PublicKey(x963Representation: tlsHexData(try TLSFixtures.string(v, "public_key_x963_hex")))
        let der = try XCTUnwrap(tlsBase64URLDecoded(try TLSFixtures.string(v, "signature_der_b64url")))
        let signature = try P256.Signing.ECDSASignature(derRepresentation: der)
        let otherPin = try TLSFixtures.certPin(TLSFixtures.p256Other)
        let other = try ActProof.rotateBytes(deviceId: "dev_1", requestId: "r1", serverPin: otherPin)
        XCTAssertFalse(key.isValidSignature(signature, for: other), "the proof is bound to the pin")
    }

    func testTheFixtureProofIsTheVectorsSignature() throws {
        let proof = try TLSFixtures.string(TLSFixtures.wireJSON("client-device-rotate-token-with-proof.json"), "proof")
        XCTAssertEqual(proof, try TLSFixtures.string(proofVector(), "signature_der_b64url"))
    }

    func testAControlCharacterInAnyFieldIsRefused() throws {
        let pin = try TLSFixtures.vectorPin()
        for bad in ["r1\nx", "r\u{0}1", "r1\r", "\u{7F}r1", "r\t1"] {
            XCTAssertThrowsError(try ActProof.rotateBytes(deviceId: "dev_1", requestId: bad, serverPin: pin)) {
                XCTAssertEqual($0 as? ActProofError, .controlCharacter)
            }
            XCTAssertThrowsError(try ActProof.rotateBytes(deviceId: bad, requestId: "r1", serverPin: pin))
        }
    }
}
