// NostromoKit — SlackWire.swift
//
// Wire types for Fred's Slack frames: `slack_state`, `slack_conversation`, `slack_result`. Mirrors the
// daemon's serialisers (goldens: `tests/fixtures/fred/slack-*.json`). Every closed vocabulary decodes an
// unrecognised word to a fallback, so a newer daemon never fails a frame.

import Foundation

public enum SlackConvKind: String, Codable, Equatable {
    case im, mpim, `public`, `private`
    case unknown

    public init(from decoder: Decoder) throws {
        let word = try decoder.singleValueContainer().decode(String.self)
        self = SlackConvKind(rawValue: word) ?? .unknown
    }
}

public enum SlackSection: String, Codable, Equatable {
    case dms, unread, channels
    case unknown

    public init(from decoder: Decoder) throws {
        let word = try decoder.singleValueContainer().decode(String.self)
        self = SlackSection(rawValue: word) ?? .unknown
    }
}

public struct SlackWorkspace: Codable, Equatable {
    public let name: String
    public let domain: String
    public let teamId: String

    enum CodingKeys: String, CodingKey { case name, domain, teamId = "team_id" }

    public init(name: String, domain: String, teamId: String) {
        self.name = name; self.domain = domain; self.teamId = teamId
    }
}

public struct SlackMe: Codable, Equatable {
    public let userId: String
    public let name: String

    enum CodingKeys: String, CodingKey { case userId = "user_id", name }

    public init(userId: String, name: String) { self.userId = userId; self.name = name }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        userId = try c.decode(String.self, forKey: .userId)
        name   = try c.decodeIfPresent(String.self, forKey: .name) ?? ""
    }
}

public struct SlackConversationRow: Codable, Equatable, Identifiable {
    public let id: String
    public let kind: SlackConvKind
    public let name: String
    public let isExtShared: Bool
    public let unread: Int
    public let mentions: Int
    /// Slack's own timestamp string, kept as text.
    public let latestAt: String?
    public let section: SlackSection

    enum CodingKeys: String, CodingKey {
        case id, kind, name, unread, mentions, section
        case isExtShared = "is_ext_shared"
        case latestAt    = "latest_at"
    }

    public init(id: String, kind: SlackConvKind, name: String, isExtShared: Bool = false, unread: Int = 0,
                mentions: Int = 0, latestAt: String? = nil, section: SlackSection) {
        self.id = id; self.kind = kind; self.name = name; self.isExtShared = isExtShared
        self.unread = unread; self.mentions = mentions; self.latestAt = latestAt; self.section = section
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id          = try c.decode(String.self, forKey: .id)
        kind        = try c.decodeIfPresent(SlackConvKind.self, forKey: .kind) ?? .unknown
        name        = try c.decodeIfPresent(String.self, forKey: .name) ?? ""
        isExtShared = try c.decodeIfPresent(Bool.self, forKey: .isExtShared) ?? false
        unread      = try c.decodeIfPresent(Int.self, forKey: .unread) ?? 0
        mentions    = try c.decodeIfPresent(Int.self, forKey: .mentions) ?? 0
        latestAt    = try c.decodeIfPresent(String.self, forKey: .latestAt)
        section     = try c.decodeIfPresent(SlackSection.self, forKey: .section) ?? .unknown
    }
}

private struct LossySlackRow: Decodable {
    let row: SlackConversationRow?
    init(from decoder: Decoder) throws { row = try? SlackConversationRow(from: decoder) }
}

public struct SlackState: Codable, Equatable {
    public let status: FredSourceStatus
    public let workspace: SlackWorkspace?
    public let me: SlackMe?
    public let elsewhereHost: String?
    /// False when the sign-in has no write permission for marking read; absent from older daemons (true).
    public let markReadAvailable: Bool
    /// In the daemon's order; the apps never re-sort. Empty whenever the source is not signed in.
    public let conversations: [SlackConversationRow]

    enum CodingKeys: String, CodingKey {
        case status, workspace, me, conversations
        case elsewhereHost     = "elsewhere_host"
        case markReadAvailable = "mark_read_available"
    }

    public init(status: FredSourceStatus, workspace: SlackWorkspace? = nil, me: SlackMe? = nil,
                elsewhereHost: String? = nil, markReadAvailable: Bool = true,
                conversations: [SlackConversationRow] = []) {
        self.status = status; self.workspace = workspace; self.me = me; self.elsewhereHost = elsewhereHost
        self.markReadAvailable = markReadAvailable; self.conversations = conversations
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        status            = try c.decode(FredSourceStatus.self, forKey: .status)
        workspace         = try c.decodeIfPresent(SlackWorkspace.self, forKey: .workspace)
        me                = try c.decodeIfPresent(SlackMe.self, forKey: .me)
        elsewhereHost     = try c.decodeIfPresent(String.self, forKey: .elsewhereHost)
        markReadAvailable = try c.decodeIfPresent(Bool.self, forKey: .markReadAvailable) ?? true
        conversations     = (try c.decodeIfPresent([LossySlackRow].self, forKey: .conversations) ?? [])
            .compactMap(\.row)
    }
}

/// Why a Slack request was refused. Closed; an unrecognised word is `.other`.
public enum SlackRefusal: String, Codable, Equatable, CaseIterable {
    case notOperatorApp        = "not_operator_app"
    case notSignedIn           = "not_signed_in"
    case badTokenFormat        = "bad_token_format"
    case authFailed            = "auth_failed"
    case missingScopes         = "missing_scopes"
    case unexpectedWriteScopes = "unexpected_write_scopes"
    case keychainDenied        = "keychain_denied"
    case keychainUnavailable   = "keychain_unavailable"
    case unsupportedHost       = "unsupported_host"
    case rateLimited           = "rate_limited"
    case beyondNewest          = "beyond_newest"
    case notFound              = "not_found"
    case network
    case markReadUnavailable   = "mark_read_unavailable"
    case markReadOlder         = "mark_read_older"
    case other

    public init(from decoder: Decoder) throws {
        let word = try decoder.singleValueContainer().decode(String.self)
        self = SlackRefusal(rawValue: word) ?? .other
    }
}

public enum SlackOp: String, Codable, Equatable {
    case markRead = "mark_read"
    case signIn   = "sign_in"
    case signOut  = "sign_out"
    case conversation
    case unknown

    public init(from decoder: Decoder) throws {
        let word = try decoder.singleValueContainer().decode(String.self)
        self = SlackOp(rawValue: word) ?? .unknown
    }
}

public struct SlackResult: Codable, Equatable {
    public let requestId: String
    public let op: SlackOp
    public let ok: Bool
    public let reason: SlackRefusal?

    enum CodingKeys: String, CodingKey { case requestId = "request_id", op, ok, reason }

    public init(requestId: String, op: SlackOp, ok: Bool, reason: SlackRefusal? = nil) {
        self.requestId = requestId; self.op = op; self.ok = ok; self.reason = reason
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        requestId = try c.decode(String.self, forKey: .requestId)
        op        = try c.decodeIfPresent(SlackOp.self, forKey: .op) ?? .unknown
        ok        = try c.decodeIfPresent(Bool.self, forKey: .ok) ?? false
        let word  = try c.decodeIfPresent(SlackRefusal.self, forKey: .reason)
        // A refusal without a reason is still a refusal.
        reason    = ok ? nil : (word ?? .other)
    }
}

// MARK: - Messages (for the conversation view, S1f)

/// One run of a message's text. Unknown shapes decode to `.unknown` and draw nothing.
public indirect enum SlackSegment: Decodable, Equatable {
    case text(String)
    case mention(String)
    case group(String)
    case channel(String)
    case link(url: String, label: String)
    case emoji(unicode: String?, name: String)
    case code(String)
    case pre(String)
    case bold([SlackSegment])
    case italic([SlackSegment])
    case strike([SlackSegment])
    case unknown

    enum CodingKeys: String, CodingKey { case t, text, name, url, label, unicode, children }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let tag = try c.decodeIfPresent(String.self, forKey: .t) ?? ""
        func str(_ k: CodingKeys) -> String? { try? c.decodeIfPresent(String.self, forKey: k) }
        func kids() -> [SlackSegment] { (try? c.decodeIfPresent([SlackSegment].self, forKey: .children)) ?? [] }
        switch tag {
        case "text":    self = str(.text).map(SlackSegment.text) ?? .unknown
        case "mention": self = str(.name).map(SlackSegment.mention) ?? .unknown
        case "group":   self = str(.name).map(SlackSegment.group) ?? .unknown
        case "channel": self = str(.name).map(SlackSegment.channel) ?? .unknown
        case "link":
            if let url = str(.url) { self = .link(url: url, label: str(.label) ?? url) } else { self = .unknown }
        case "emoji":
            if let name = str(.name) { self = .emoji(unicode: str(.unicode), name: name) } else { self = .unknown }
        case "code":    self = str(.text).map(SlackSegment.code) ?? .unknown
        case "pre":     self = str(.text).map(SlackSegment.pre) ?? .unknown
        case "bold":    self = .bold(kids())
        case "italic":  self = .italic(kids())
        case "strike":  self = .strike(kids())
        default:        self = .unknown
        }
    }
}

public struct SlackFile: Codable, Equatable {
    public let name: String
    public let filetype: String
}

public struct SlackMessageWire: Decodable, Equatable {
    public let ts: String
    public let userName: String
    public let at: Date?
    public let segments: [SlackSegment]
    public let edited: Bool
    public let threadTs: String?
    public let replyCount: Int
    public let files: [SlackFile]
    public let mentionsMe: Bool

    enum CodingKeys: String, CodingKey {
        case ts, at, segments, edited, files
        case userName   = "user_name"
        case threadTs   = "thread_ts"
        case replyCount = "reply_count"
        case mentionsMe = "mentions_me"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        ts         = try c.decode(String.self, forKey: .ts)
        userName   = try c.decodeIfPresent(String.self, forKey: .userName) ?? ""
        at         = try? c.decodeIfPresent(Date.self, forKey: .at)
        segments   = try c.decodeIfPresent([SlackSegment].self, forKey: .segments) ?? []
        edited     = try c.decodeIfPresent(Bool.self, forKey: .edited) ?? false
        threadTs   = try c.decodeIfPresent(String.self, forKey: .threadTs)
        replyCount = try c.decodeIfPresent(Int.self, forKey: .replyCount) ?? 0
        files      = try c.decodeIfPresent([SlackFile].self, forKey: .files) ?? []
        mentionsMe = try c.decodeIfPresent(Bool.self, forKey: .mentionsMe) ?? false
    }
}

public struct SlackConversationFrame: Decodable, Equatable {
    public let requestId: String
    public let conversation: String
    public let threadTs: String?
    public let messages: [SlackMessageWire]
    public let hasMore: Bool
    public let newestShownTs: String?

    enum CodingKeys: String, CodingKey {
        case conversation, messages
        case requestId     = "request_id"
        case threadTs      = "thread_ts"
        case hasMore       = "has_more"
        case newestShownTs = "newest_shown_ts"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        requestId     = try c.decode(String.self, forKey: .requestId)
        conversation  = try c.decode(String.self, forKey: .conversation)
        threadTs      = try c.decodeIfPresent(String.self, forKey: .threadTs)
        messages      = try c.decodeIfPresent([SlackMessageWire].self, forKey: .messages) ?? []
        hasMore       = try c.decodeIfPresent(Bool.self, forKey: .hasMore) ?? false
        newestShownTs = try c.decodeIfPresent(String.self, forKey: .newestShownTs)
    }
}
