// NostromoKit — ServerKeyRule.swift
//
// When may this device trust a server key it has not pinned? One rule for every way a key reaches
// the pairing flow (the in-app scanner, a `nostromo://` link opened by Camera or Safari, a typed
// address whose key `ServerKeyProbe` read, and Settings). The decision is made on the KEY, never on
// how a host is spelled:
//
//   no key offered (a link without `fp`)                       -> nothing is sent
//   no pin saved (no pairing, or a pinless one)                -> go on
//   the saved pin is the offered key (at any host)             -> go on
//   the saved pin is NOT the offered key, at the saved host (`sameHost`):
//     Settings ▸ Secure this iPhone / Compare server key, by hand -> replace it (the red warning)
//     anything else                                              -> "server key changed"; nothing is
//                                                                   sent (no PairCheck, no proof, no code)
//   the saved pin is NOT the offered key, anywhere else        -> a different server: never the D6
//                                                                proof, never "same server"; only the
//                                                                different-server confirmation (both keys
//                                                                shown, content wiped) can pair
//
// "Any pin" means any: a pinned pairing whose token is not secured yet counts exactly like a secured
// one. A link can never ask for the replace path; only Settings passes `.settingsReplace`
// (`tests/ios_policy/test_ios_tls_policy.py`).
//
// `sameHost` compares canonical forms: case, brackets and one trailing dot are ignored; IPv6 is
// compared by address, and an IPv4-mapped IPv6 address is its IPv4 address. An IPv4 text that is not
// a strict dotted quad (leading zeros, fewer parts, hex) is refused as an alias: it equals only the
// identical text. A host name never equals an IP address (hence the key-first rule).

import Foundation

/// How a server key reached the pairing flow.
public enum KeyEntry: Equatable, Sendable {
    /// The in-app QR scanner.
    case scan
    /// A `nostromo://` link (the system Camera, Safari, another app).
    case link
    /// A typed address; the key was read by `ServerKeyProbe`.
    case typed
    /// Settings ▸ Secure this iPhone (scan) or Compare server key, chosen by hand: the only entry that
    /// may replace a saved key.
    case settingsReplace
}

public enum ServerKeyVerdict: Equatable, Sendable {
    case proceed
    /// The saved key `old` is replaced (only `.settingsReplace`).
    case replace(old: ServerPin)
    /// Another key than the one saved for this host: nothing is sent. `seen` is its fingerprint.
    case serverKeyChanged(seen: String)
    /// No key was offered: nothing is sent.
    case noKey
    /// Another key than the saved one, met somewhere other than the saved host: another server. The D6
    /// proof never goes to it and it is never "same server" (`saved`: the key this device has pinned).
    case differentServer(saved: ServerPin)
}

public enum ServerKeyRule {
    /// `credential`: the saved pairing, if any; `savedHost`: the address it is used at (nil: none).
    /// `host`: where the offered key `offered` was met.
    public static func verdict(credential: DeviceCredential?, savedHost: String?, host: String,
                               offered: ServerPin?, entry: KeyEntry) -> ServerKeyVerdict {
        guard let offered else { return .noKey }
        guard let saved = credential?.serverPin, !saved.matches(offered) else { return .proceed }
        guard let savedHost, sameHost(savedHost, host) else { return .differentServer(saved: saved) }
        return entry == .settingsReplace ? .replace(old: saved) : .serverKeyChanged(seen: offered.fingerprint)
    }

    /// Whether two spellings name the same host (see the header).
    public static func sameHost(_ a: String, _ b: String) -> Bool {
        canonical(a) == canonical(b)
    }

    static func canonical(_ host: String) -> String {
        var text = host.lowercased()
        if text.hasPrefix("["), text.hasSuffix("]") { text = String(text.dropFirst().dropLast()) }
        if text.hasSuffix(".") { text = String(text.dropLast()) }
        if let v4 = strictIPv4(text) { return v4 }
        // An IPv6 text with a dotted IPv4 tail holds the same strict dotted quad.
        let dottedTail = text.contains(".") ? text.split(separator: ":").last.map(String.init) : nil
        if text.contains(":"), dottedTail.map({ strictIPv4($0) != nil }) ?? true, let v6 = ipv6Bytes(text) {
            if v6[0..<10].allSatisfy({ $0 == 0 }), v6[10] == 0xff, v6[11] == 0xff {
                return v6[12...].map(String.init).joined(separator: ".")
            }
            return "[" + v6.map { String(format: "%02x", $0) }.joined() + "]"
        }
        // A host name, or an IPv4 text that is not a strict dotted quad: only the same text matches it.
        return text
    }

    /// `a.b.c.d`, each 0-255 in decimal without leading zeros; nil for anything else.
    private static func strictIPv4(_ text: String) -> String? {
        let parts = text.split(separator: ".", omittingEmptySubsequences: false)
        guard parts.count == 4 else { return nil }
        for part in parts {
            guard (1...3).contains(part.count), part.allSatisfy({ $0.isASCII && $0.isNumber }),
                  part == "0" || part.first != "0", let value = Int(part), value <= 255 else { return nil }
        }
        return text
    }

    private static func ipv6Bytes(_ text: String) -> [UInt8]? {
        var address = in6_addr()
        guard inet_pton(AF_INET6, text, &address) == 1 else { return nil }
        return withUnsafeBytes(of: &address) { Array($0) }
    }
}
