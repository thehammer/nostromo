// NostromoKit — FredArchiveWire.swift
//
// Wire types for archiving Fred mail: the `fred_archive_result` frame and the `archive` list of
// `fred_state`. Mirrors `src/ipc/fred_archive_verbs.rs` (golden:
// `tests/fixtures/fred/fred-archive-frames.json`). Every closed vocabulary decodes an unrecognised word
// to `.unknown`, so a newer daemon never fails a frame.

import Foundation

public enum FredArchiveOp: String, Codable, Equatable {
    case archive, undo
    case unknown

    public init(from decoder: Decoder) throws {
        let word = try decoder.singleValueContainer().decode(String.self)
        self = FredArchiveOp(rawValue: word) ?? .unknown
    }
}

/// Why an archive or undo did not happen.
public enum FredArchiveReason: String, Codable, Equatable {
    case notOperatorApp  = "not_operator_app"
    case invalidRequest  = "invalid_request"
    case notInInbox      = "not_in_inbox"
    case notMicrosoft    = "not_microsoft"
    case undoNotAllowed  = "undo_not_allowed"
    case needsPermission = "needs_permission"
    case alreadyGone     = "already_gone"
    case throttled
    case serverError     = "server_error"
    case network
    case signInExpired   = "sign_in_expired"
    /// An undo gave up: the message is still in the Archive folder.
    case inArchiveFolder = "in_archive_folder"
    /// The message may be in the Inbox or the Archive folder; its row is back until the Inbox is read again.
    case unconfirmed
    case unknown

    public init(from decoder: Decoder) throws {
        let word = try decoder.singleValueContainer().decode(String.self)
        self = FredArchiveReason(rawValue: word) ?? .unknown
    }
}

/// Where a message being archived has got to.
public enum FredArchiveState: String, Codable, Equatable {
    case pending, archived
    case movingBack = "moving_back"
    case unknown

    public init(from decoder: Decoder) throws {
        let word = try decoder.singleValueContainer().decode(String.self)
        self = FredArchiveState(rawValue: word) ?? .unknown
    }
}

public struct FredArchiveRow: Codable, Equatable {
    public let messageId: String
    public let state: FredArchiveState

    enum CodingKeys: String, CodingKey { case messageId = "message_id", state }

    public init(messageId: String, state: FredArchiveState) {
        self.messageId = messageId; self.state = state
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        messageId = try c.decode(String.self, forKey: .messageId)
        state     = try c.decodeIfPresent(FredArchiveState.self, forKey: .state) ?? .unknown
    }
}

public struct FredArchiveResult: Codable, Equatable {
    public let requestId: String
    public let op: FredArchiveOp
    public let ok: Bool
    public let reason: FredArchiveReason?
    public let messageId: String?

    enum CodingKeys: String, CodingKey {
        case op, ok, reason
        case requestId = "request_id"
        case messageId = "message_id"
    }

    public init(requestId: String, op: FredArchiveOp, ok: Bool, reason: FredArchiveReason? = nil,
                messageId: String? = nil) {
        self.requestId = requestId; self.op = op; self.ok = ok; self.reason = reason
        self.messageId = messageId
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        requestId = try c.decode(String.self, forKey: .requestId)
        op        = try c.decodeIfPresent(FredArchiveOp.self, forKey: .op) ?? .unknown
        ok        = try c.decodeIfPresent(Bool.self, forKey: .ok) ?? false
        let word  = try c.decodeIfPresent(FredArchiveReason.self, forKey: .reason)
        // A refusal without a reason is still a refusal.
        reason    = ok ? nil : (word ?? .unknown)
        messageId = try c.decodeIfPresent(String.self, forKey: .messageId)
    }
}

private struct LossyFredArchiveRow: Decodable {
    let row: FredArchiveRow?
    init(from decoder: Decoder) throws { row = try? FredArchiveRow(from: decoder) }
}

/// Only the `archive` list of a `fred_state` frame. Separate so that `ServerMsg.fredState` keeps its
/// four associated values: iOS stays read-only and shows archives as rows leaving. The Mac app decodes
/// frames itself (`NostromodClient.swift`).
public struct FredStateArchive: Decodable, Equatable {
    public let archive: [FredArchiveRow]

    enum CodingKeys: String, CodingKey { case archive }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        archive = (try c.decodeIfPresent([LossyFredArchiveRow].self, forKey: .archive) ?? [])
            .compactMap(\.row)
    }
}
