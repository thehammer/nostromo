// NostromoKit — ApprovalLink.swift
//
// The `nostromo://approval?host=<h>[&tag=<t>]` link: open the chat of a session whose approval waits
// (device approvals, slice 2). Pure and strict like `PairLink`: a malformed link is `nil` and does
// nothing. A link carries no request text and never answers anything; it only names where to look.

import Foundation

public struct ApprovalLink: Hashable, Sendable {
    public let host: String
    public let tag: String?

    public init(host: String, tag: String? = nil) {
        self.host = host
        self.tag = tag
    }

    /// The most bytes a focus tag has (the daemon's bound).
    public static let maxTagBytes = 64

    public static func parse(_ url: URL) -> ApprovalLink? {
        guard url.scheme?.lowercased() == "nostromo", url.host?.lowercased() == "approval",
              let items = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems
        else { return nil }
        var values: [String: String] = [:]
        for item in items {
            // A repeated key is ambiguous: refuse rather than pick one.
            if values[item.name] != nil { return nil }
            values[item.name] = item.value ?? ""
        }
        guard let host = values["host"], isValidHost(host) else { return nil }
        if let tag = values["tag"] {
            guard isValidTag(tag) else { return nil }
            return ApprovalLink(host: host, tag: tag)
        }
        return ApprovalLink(host: host)
    }

    /// The daemon's `vocab::host_label` rule: `^[a-z][a-z0-9-]{0,15}$`.
    public static func isValidHost(_ host: String) -> Bool {
        let bytes = Array(host.utf8)
        guard (1 ... 16).contains(bytes.count), (0x61 ... 0x7A).contains(bytes[0]) else { return false }
        return bytes.allSatisfy { ($0 >= 0x61 && $0 <= 0x7A) || ($0 >= 0x30 && $0 <= 0x39) || $0 == UInt8(ascii: "-") }
    }

    /// A focus tag: `[A-Za-z0-9._-]`, at most 64 bytes, never `.` or `..`.
    public static func isValidTag(_ tag: String) -> Bool {
        let bytes = Array(tag.utf8)
        guard !bytes.isEmpty, bytes.count <= maxTagBytes, tag != ".", tag != ".." else { return false }
        return bytes.allSatisfy {
            ($0 >= 0x30 && $0 <= 0x39) || ($0 >= 0x41 && $0 <= 0x5A) || ($0 >= 0x61 && $0 <= 0x7A)
                || $0 == UInt8(ascii: "-") || $0 == UInt8(ascii: "_") || $0 == UInt8(ascii: ".")
        }
    }
}
