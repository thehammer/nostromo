// NostromoKit — PairLink.swift
//
// The `nostromo://pair?v=1&host=&port=&code=[&fp=]` link a `nostromo device pair` QR carries (PRD-AC6).
// Pure and strict: anything malformed is an error, and a malformed link never sends anything
// (W11-11). `fp` (T1) is the server's pin without `sha256/`; a link without it cannot set up a
// secure connection, and this app refuses to pair from it.

import Foundation

public struct PairLink: Hashable {
    public let host: String
    public let port: UInt16
    /// Six digits.
    public let code: String
    /// The server's TLS key, from `fp`; nil when the link has none.
    public let serverPin: ServerPin?

    public enum ParseError: Error, Equatable {
        case notAPairLink
        case unsupportedVersion
        case badHost
        case badPort
        case badCode
        /// `fp` is present but is not a pin.
        case badPin
    }

    public init(host: String, port: UInt16, code: String, serverPin: ServerPin? = nil) {
        self.host = host
        self.port = port
        self.code = code
        self.serverPin = serverPin
    }

    /// The only parameter names a link may carry, exactly as written (no case folding, no escapes).
    static let names: Set<String> = ["v", "host", "port", "code", "fp"]

    public static func parse(_ url: URL) -> Result<PairLink, ParseError> {
        guard url.scheme?.lowercased() == "nostromo", url.host?.lowercased() == "pair",
              url.user == nil, url.password == nil, url.fragment == nil,
              let components = URLComponents(url: url, resolvingAgainstBaseURL: false),
              components.percentEncodedFragment == nil,
              let items = components.percentEncodedQueryItems
        else { return .failure(.notAPairLink) }

        // Names are literal: an escaped, unknown or repeated name refuses the whole link. Values are
        // decoded once.
        var values: [String: String] = [:]
        for item in items {
            guard names.contains(item.name), values[item.name] == nil,
                  let value = (item.value ?? "").removingPercentEncoding
            else { return .failure(.notAPairLink) }
            values[item.name] = value
        }

        guard values["v"] == "1" else { return .failure(.unsupportedVersion) }
        guard let host = values["host"], isValidHost(host) else { return .failure(.badHost) }
        guard let portText = values["port"], !portText.isEmpty,
              portText.allSatisfy({ $0.isASCII && $0.isNumber }),
              let port = UInt16(portText), port >= 1
        else { return .failure(.badPort) }
        guard let code = values["code"], isValidCode(code) else { return .failure(.badCode) }
        var pin: ServerPin?
        if let fp = values["fp"] {
            guard let parsed = ServerPin(fp: fp) else { return .failure(.badPin) }
            pin = parsed
        }
        return .success(PairLink(host: host, port: port, code: code, serverPin: pin))
    }

    /// A code is exactly six ASCII digits.
    public static func isValidCode(_ code: String) -> Bool {
        code.count == 6 && code.allSatisfy { $0.isASCII && $0.isNumber }
    }

    /// A host is non-empty and has nothing that would make it more than a host name or address.
    public static func isValidHost(_ host: String) -> Bool {
        guard !host.isEmpty, host.count <= 253 else { return false }
        return host.allSatisfy { ch in
            ch.isASCII && (ch.isLetter || ch.isNumber || "-._:[]".contains(ch))
        }
    }
}
