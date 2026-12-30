// NostromoKit — PerriDecisionDigest.swift
//
// The digests an answer to one of Perri's decisions signs, computed on the phone from what it shows and
// never read from the frame. Byte for byte the daemon's (`card_digest_bytes` in
// `src/data/perri_decisions/device.rs`, `digest_bytes` in `src/data/perri_decisions/digest.rs`); the goldens
// `tests/fixtures/act/perri-card-digest-*.json` and `perri-review-digest-*.json` hold both sides to them.
// The layout is in `docs/perri-from-devices.md`.

import Foundation
import CryptoKit

/// The only answers that exist. Nothing else can be built.
public enum PerriDecideAnswer: String, CaseIterable, Codable, Equatable {
    case approve
    case requestChanges = "request_changes"
    case leave

    /// nil for a word this build does not know.
    public init?(_ wire: PerriDeviceAnswer) {
        switch wire {
        case .approve:        self = .approve
        case .requestChanges: self = .requestChanges
        case .leave:          self = .leave
        case .unknown:        return nil
        }
    }
}

public enum PerriDecisionDigest {

    /// An approval with no body and no comments.
    public static let bareApproval = PerriDeviceReviewText(event: .approve, body: "", comments: [])

    /// The card's facts. Its state, how it was answered and why auto mode skipped it are not in it.
    public static func cardBytes(_ card: PerriDeviceDecisionCard) -> Data {
        var out = "nostromo-perri-decision/1\n"
        out += "\(card.id)\n\(card.nonce)\n\(card.offeredAtMs)\n\(card.kind.rawValue)\n\(card.recommendation.rawValue)\n"
        out += "\(card.prs.count)\n"
        for pr in card.prs {
            let fields: [String] = [
                counted(pr.repo), String(pr.number), pr.headSha, counted(pr.title), counted(pr.author),
                pr.changedLines.map { String($0) } ?? "-", pr.ci.rawValue, pr.protected ? "1" : "0",
            ]
            out += fields.joined(separator: "\t") + "\n"
        }
        out += "\(card.counts.blocking)\t\(card.counts.minor)\t\(card.counts.nit)\n"
        out += "\(counted(card.reasoning))\n"
        let review = card.review
        out += "\(review.event?.rawValue ?? "-")\t\(review.hasText ? 1 : 0)\t\(review.commentCount)\t"
        out += "\(review.textWithheld?.rawValue ?? "-")\n"
        out += "\(card.batchLabel?.rawValue ?? "-")\n"
        return Data(out.utf8)
    }

    /// The review an answer posts; nil is Leave, which posts none.
    public static func reviewBytes(_ review: PerriDeviceReviewText?) -> Data {
        var out = "nostromo-perri-review/1\n"
        guard let review else { return Data((out + "none\n").utf8) }
        out += "\(review.event.rawValue)\n\(counted(review.body))\n\(review.comments.count)\n"
        for comment in review.comments {
            out += "\(counted(comment.path))\t\(comment.line)\t\(comment.side.rawValue)\t\(counted(comment.body))\n"
        }
        return Data(out.utf8)
    }

    /// `base64url_nopad(SHA-256(bytes))`.
    public static func digest(of bytes: Data) -> String {
        ActProof.base64url(Data(SHA256.hash(data: bytes)))
    }

    private static func counted(_ text: String) -> String { "\(text.utf8.count):\(text)" }
}
