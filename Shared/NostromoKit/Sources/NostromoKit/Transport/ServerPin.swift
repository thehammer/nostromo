// NostromoKit — ServerPin.swift
//
// The primary's TLS identity as a device remembers it (T1, `docs/device-tls.md`). The primary has one
// self-made P-256 key and no CA; a device trusts it by its **pin**:
//
//   pin         = "sha256/" + base64url-no-padding(SHA-256(DER SubjectPublicKeyInfo))
//   fingerprint = the first 64 bits of that SHA-256, 16 upper-case hex digits in four groups
//                 ("4F2A 91C3 7B10 E5D2"), what a person compares
//
// For P-256 the SPKI is a fixed 26-byte prefix and the 65-byte X9.63 point, so the pin is computed from
// the point alone. Vector: `tests/fixtures/tls/pin-vector.json`. A pin comes from a pairing QR (`fp=`)
// or from a person comparing the fingerprint, never from a frame.

import Foundation
import CryptoKit
import Security

public struct ServerPin: Codable, Hashable, Sendable, CustomStringConvertible {
    /// `sha256/` + 43 base64url characters.
    public let value: String

    /// The DER SubjectPublicKeyInfo prefix of an uncompressed P-256 key (id-ecPublicKey, prime256v1).
    static let p256SPKIPrefix: [UInt8] = [
        0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08,
        0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
    ]
    private static let prefix = "sha256/"
    private static let base64URLAlphabet = Set("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_")

    /// Strict: `sha256/` and exactly the 43 base64url characters (no padding) of a 32-byte hash.
    public init?(_ text: String) {
        guard text.hasPrefix(Self.prefix) else { return nil }
        let body = String(text.dropFirst(Self.prefix.count))
        guard Self.hashBytes(body) != nil else { return nil }
        value = text
    }

    /// A pairing link's `fp`: the pin without `sha256/`.
    public init?(fp: String) {
        self.init(Self.prefix + fp)
    }

    /// The pin of a P-256 public key given as its X9.63 point (65 bytes, `0x04 ‖ X ‖ Y`).
    public static func pin(forP256X963 point: Data) -> ServerPin? {
        guard point.count == 65, point.first == 0x04 else { return nil }
        let spki = Data(p256SPKIPrefix) + point
        let hash = Data(SHA256.hash(data: spki))
        return ServerPin(prefix + hash.base64URLEncodedNoPadding)
    }

    /// The pin of the leaf certificate's key in `trust`, or nil when the leaf is missing or its key
    /// is anything but an EC P-256 key. Reads the key only: never evaluates the trust (names and
    /// dates are not the identity; the primary reissues its certificate with the same key).
    public static func pin(from trust: SecTrust) -> ServerPin? {
        guard let chain = SecTrustCopyCertificateChain(trust) as? [SecCertificate],
              let leaf = chain.first,
              let key = SecCertificateCopyKey(leaf),
              let attributes = SecKeyCopyAttributes(key) as? [String: Any],
              attributes[kSecAttrKeyType as String] as? String == kSecAttrKeyTypeECSECPrimeRandom as String,
              (attributes[kSecAttrKeySizeInBits as String] as? NSNumber)?.intValue == 256,
              let point = SecKeyCopyExternalRepresentation(key, nil) as Data?
        else { return nil }
        return pin(forP256X963: point)
    }

    /// What a pairing link carries: the pin without `sha256/`.
    public var fp: String { String(value.dropFirst(Self.prefix.count)) }

    /// `4F2A 91C3 7B10 E5D2`.
    public var fingerprint: String {
        let bytes = Self.hashBytes(fp) ?? Data()
        let hex = bytes.prefix(8).map { String(format: "%02X", $0) }.joined()
        return stride(from: 0, to: hex.count, by: 4).map { i in
            let start = hex.index(hex.startIndex, offsetBy: i)
            return String(hex[start..<hex.index(start, offsetBy: 4)])
        }.joined(separator: " ")
    }

    /// Compares in constant time over the pin's bytes.
    public func matches(_ other: ServerPin) -> Bool {
        let a = Array(value.utf8), b = Array(other.value.utf8)
        guard a.count == b.count else { return false }
        var diff: UInt8 = 0
        for i in 0..<a.count { diff |= a[i] ^ b[i] }
        return diff == 0
    }

    public var description: String { value }

    // MARK: - Codable (a single string)

    public init(from decoder: Decoder) throws {
        let text = try decoder.singleValueContainer().decode(String.self)
        guard let pin = ServerPin(text) else {
            throw DecodingError.dataCorrupted(.init(codingPath: decoder.codingPath, debugDescription: "not a pin"))
        }
        self = pin
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.singleValueContainer()
        try container.encode(value)
    }

    /// The 32 hash bytes of a 43-character base64url body, or nil.
    private static func hashBytes(_ body: String) -> Data? {
        guard body.count == 43, body.allSatisfy({ base64URLAlphabet.contains($0) }) else { return nil }
        let standard = body.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/") + "="
        guard let data = Data(base64Encoded: standard), data.count == 32 else { return nil }
        // A non-canonical last character (stray low bits) decodes too: refuse it, so one key has one pin.
        guard data.base64URLEncodedNoPadding == body else { return nil }
        return data
    }
}
