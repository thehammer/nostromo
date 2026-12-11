// NostromoKit — ServerPinTests.swift
//
// The primary's TLS identity as a device remembers it (T1, `docs/device-tls.md`):
//   pin         = "sha256/" + base64url-no-padding(SHA-256(DER SubjectPublicKeyInfo))
//   fingerprint = first 8 bytes of that hash, upper-case hex, four groups of four
// Checked against T1's vector (`tests/fixtures/tls/pin-vector.json`) and against real certificates
// (`Fixtures/tls/certs.json`). Parsing is strict so one key has exactly one pin. Only an EC P-256 key
// has a pin at all.

import XCTest
import Security
@testable import NostromoKit

final class ServerPinTests: XCTestCase {

    private func vector() throws -> [String: Any] { try TLSFixtures.wireJSON("pin-vector.json") }

    // MARK: - The vector

    func testThePinOfTheVectorsP256PointIsTheVectorsPinAndFingerprint() throws {
        let v = try vector()
        let point = tlsHexData(try TLSFixtures.string(v, "public_key_x963_hex"))
        let pin = try XCTUnwrap(ServerPin.pin(forP256X963: point))
        XCTAssertEqual(pin.value, try TLSFixtures.string(v, "pin"))
        XCTAssertEqual(pin.fingerprint, try TLSFixtures.string(v, "fingerprint"))
    }

    func testAPointThatIsNotAnUncompressedP256PointHasNoPin() throws {
        let point = tlsHexData(try TLSFixtures.string(vector(), "public_key_x963_hex"))
        XCTAssertNil(ServerPin.pin(forP256X963: point.dropLast()), "64 bytes")
        XCTAssertNil(ServerPin.pin(forP256X963: point + Data([0])), "66 bytes")
        var compressedMarker = point
        compressedMarker[compressedMarker.startIndex] = 0x02
        XCTAssertNil(ServerPin.pin(forP256X963: compressedMarker), "not 0x04-prefixed")
        XCTAssertNil(ServerPin.pin(forP256X963: Data()))
    }

    // MARK: - fp round trip

    func testAPinRoundTripsThroughItsFp() throws {
        let pin = try TLSFixtures.vectorPin()
        XCTAssertFalse(pin.fp.hasPrefix("sha256/"))
        XCTAssertEqual(pin.fp.count, 43)
        XCTAssertEqual(ServerPin(fp: pin.fp), pin)
        XCTAssertEqual(ServerPin(fp: pin.fp)?.value, pin.value)
    }

    func testTheFpOfTheVectorIsThePairLinksFp() throws {
        let link = try TLSFixtures.wireJSON("pair-link-with-fp.json")
        XCTAssertEqual(try TLSFixtures.vectorPin().fp, try TLSFixtures.string(link, "fp"))
    }

    // MARK: - Strict parsing

    private var body: String { "rhiRHf52-8ly7bTSm8h2Ybx-R5K3wjN8fy8IVWSSWAM" }

    func testTheCanonicalPinParses() {
        XCTAssertNotNil(ServerPin("sha256/" + body))
    }

    func testAPinWithoutTheSha256PrefixIsRefused() {
        XCTAssertNil(ServerPin(body))
        XCTAssertNil(ServerPin("SHA256/" + body))
        XCTAssertNil(ServerPin("sha1/" + body))
        XCTAssertNil(ServerPin("sha256:" + body))
        XCTAssertNil(ServerPin(" sha256/" + body))
    }

    func testAPinOfTheWrongLengthIsRefused() {
        XCTAssertNil(ServerPin("sha256/" + String(body.dropLast())), "42 characters")
        XCTAssertNil(ServerPin("sha256/" + body + "A"), "44 characters")
        XCTAssertNil(ServerPin("sha256/"), "empty")
        XCTAssertNil(ServerPin(fp: ""))
        XCTAssertNil(ServerPin(fp: String(body.prefix(22))))
    }

    func testAPaddedPinIsRefused() {
        XCTAssertNil(ServerPin("sha256/" + body + "="))
        XCTAssertNil(ServerPin("sha256/" + String(body.dropLast()) + "="))
        XCTAssertNil(ServerPin(fp: body + "="))
    }

    func testAPinWithCharactersOutsideBase64urlIsRefused() {
        for bad in ["+", "/", ".", " ", "%", "~", "é"] {
            var chars = Array(body)
            chars[10] = Character(bad)
            XCTAssertNil(ServerPin("sha256/" + String(chars)), "\"\(bad)\" in the body")
        }
        // The standard alphabet's version of the same hash is not the pin.
        let standard = body.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        XCTAssertNil(ServerPin("sha256/" + standard))
    }

    func testANonCanonicalLastCharacterIsRefusedSoOneKeyHasOnePin() {
        // 43 characters carry 258 bits for a 256-bit hash: the last character's two low bits must be
        // zero. "M" (001100) is canonical; "N" (001101), "O" and "P" decode to the same 32 bytes.
        XCTAssertEqual(body.last, "M")
        for stray in ["N", "O", "P"] {
            XCTAssertNil(ServerPin("sha256/" + String(body.dropLast()) + stray), "last character \(stray)")
        }
    }

    // MARK: - From a certificate (names and dates are not the identity)

    func testThePinOfAnExpiredP256CertificateIsItsKeysPin() throws {
        let trust = try TLSFixtures.trust(TLSFixtures.p256Expired)
        let pin = try XCTUnwrap(ServerPin.pin(from: trust), "an expired certificate still has a key")
        XCTAssertEqual(pin, try TLSFixtures.certPin(TLSFixtures.p256Expired))
        XCTAssertEqual(pin.fingerprint, try TLSFixtures.certFingerprint(TLSFixtures.p256Expired))
    }

    func testThePinOfACertificateIsTheSPKIHashInCertsJSON() throws {
        for name in [TLSFixtures.p256Expired, TLSFixtures.p256Other] {
            let spki = tlsHexData(try TLSFixtures.string(TLSFixtures.certInfo(name), "spki_der_hex"))
            let point = spki.suffix(65)   // the X9.63 point ends the SPKI
            XCTAssertEqual(ServerPin.pin(forP256X963: Data(point)), try TLSFixtures.certPin(name), name)
            XCTAssertEqual(ServerPin.pin(from: try TLSFixtures.trust(name)), try TLSFixtures.certPin(name), name)
        }
    }

    func testTwoP256KeysHaveDifferentPins() throws {
        let a = try XCTUnwrap(ServerPin.pin(from: TLSFixtures.trust(TLSFixtures.p256Expired)))
        let b = try XCTUnwrap(ServerPin.pin(from: TLSFixtures.trust(TLSFixtures.p256Other)))
        XCTAssertNotEqual(a, b)
        XCTAssertNotEqual(a.fingerprint, b.fingerprint)
    }

    func testAKeyThatIsNotP256HasNoPin() throws {
        XCTAssertNil(ServerPin.pin(from: try TLSFixtures.trust(TLSFixtures.p384)), "P-384")
        XCTAssertNil(ServerPin.pin(from: try TLSFixtures.trust(TLSFixtures.rsa2048)), "RSA 2048")
    }

    // MARK: - Fingerprint

    func testTheFingerprintIsFourGroupsOfFourUpperCaseHexDigits() throws {
        for pin in [try TLSFixtures.vectorPin(), try TLSFixtures.certPin(TLSFixtures.p256Other)] {
            let groups = pin.fingerprint.split(separator: " ", omittingEmptySubsequences: false)
            XCTAssertEqual(groups.count, 4, pin.fingerprint)
            for group in groups {
                XCTAssertEqual(group.count, 4, pin.fingerprint)
                XCTAssertTrue(group.allSatisfy { "0123456789ABCDEF".contains($0) }, pin.fingerprint)
            }
        }
    }

    // MARK: - Codable: a single string

    func testAPinEncodesAsASingleString() throws {
        let pin = try TLSFixtures.vectorPin()
        let data = try JSONEncoder().encode([pin])
        let decoded = try XCTUnwrap(try JSONSerialization.jsonObject(with: data) as? [Any])
        XCTAssertEqual(decoded.first as? String, pin.value)
    }

    func testAPinDecodesFromASingleStringAndRoundTrips() throws {
        let pin = try TLSFixtures.vectorPin()
        let decoded = try JSONDecoder().decode([ServerPin].self, from: Data(#"["\#(pin.value)"]"#.utf8))
        XCTAssertEqual(decoded, [pin])
        XCTAssertEqual(try JSONDecoder().decode([ServerPin].self, from: JSONEncoder().encode([pin])), [pin])
    }

    func testDecodingSomethingThatIsNotAPinFails() {
        for bad in [#"["\#(body)"]"#, #"["sha256/\#(body)="]"#, #"[""]"#, #"[42]"#, #"[{"value":"sha256/\#(body)"}]"#] {
            XCTAssertThrowsError(try JSONDecoder().decode([ServerPin].self, from: Data(bad.utf8)), bad)
        }
    }

    // MARK: - matches

    func testMatchesIsTrueOnlyForTheSamePin() throws {
        let a = try TLSFixtures.vectorPin()
        let b = try TLSFixtures.certPin(TLSFixtures.p256Other)
        XCTAssertTrue(a.matches(a))
        XCTAssertTrue(a.matches(try XCTUnwrap(ServerPin(a.value))))
        XCTAssertFalse(a.matches(b))
        XCTAssertFalse(b.matches(a))
    }
}
