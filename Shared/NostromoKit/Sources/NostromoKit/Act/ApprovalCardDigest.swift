// NostromoKit — ApprovalCardDigest.swift
//
// The digest of an approval card, computed on the phone from what it RENDERED (the lines of
// `ApprovalDisplayModel`), never read from the frame. Byte for byte the daemon's `digest_bytes`
// (`src/approvals/device.rs`); the goldens in `tests/fixtures/act/approval-card-digest-*.json` hold
// both sides to it.
//
//   nostromo-approval-card/1\n
//   {card_id}\n{nonce}\n{created_at_ms}\n{tool_name}\n
//   {byte_len(cwd)}:{cwd}\n
//   {text_omitted ? 1 : 0}\n
//   {line_count}\n
//   per line: {kind}\t{cont ? 1 : 0}\t{byte_len(orig)}:{orig}\n
//   {extra_count}\n
//   per extra: {byte_len(name)}:{name}\t{byte_len(value)}:{value}\n
//
// `orig` is a line's runs with each invisible run put back as its code point. The preview is not
// in the digest: its counts legitimately change while the daemon counts.

import Foundation
import CryptoKit

public enum ApprovalCardDigest {

    public static let prefix = "nostromo-approval-card/1"

    /// The bytes that are hashed.
    public static func bytes(cardId: String, nonce: String, createdAtMs: UInt64, toolName: String,
                             cwd: String?, textOmitted: Bool, lines: [ApprovalRenderLine],
                             extras: [ApprovalCardExtra]) -> Data {
        var out = "\(prefix)\n"
        out += "\(cardId)\n\(nonce)\n\(createdAtMs)\n\(toolName)\n"
        let cwd = cwd ?? ""
        out += "\(cwd.utf8.count):\(cwd)\n"
        out += textOmitted ? "1\n" : "0\n"
        out += "\(lines.count)\n"
        for line in lines {
            let orig = line.runs.map(\.original).joined()
            out += "\(line.kind.rawValue)\t\(line.cont ? 1 : 0)\t\(orig.utf8.count):\(orig)\n"
        }
        out += "\(extras.count)\n"
        for extra in extras {
            out += "\(extra.name.utf8.count):\(extra.name)\t\(extra.value.utf8.count):\(extra.value)\n"
        }
        return Data(out.utf8)
    }

    /// `base64url_nopad(SHA-256(bytes))`.
    public static func digest(of bytes: Data) -> String {
        ActProof.base64url(Data(SHA256.hash(data: bytes)))
    }
}
