// NostromoKit — FredNeedsYou.swift
//
// Wire types for Fred's "Needs you" list and the one set of source states, carried on the
// `fred_state` frame. Mirrors the daemon's serialisers (goldens: `tests/fixtures/fred/*.json`).
// Every enum decodes an unrecognised word to `.unknown`, so a newer daemon never fails the frame.

import Foundation

/// Which Fred source a state or row belongs to.
public enum FredSourceKind: String, Codable, Equatable, CaseIterable {
    case mail, calendar, slack
    case unknown

    public init(from decoder: Decoder) throws {
        let word = try decoder.singleValueContainer().decode(String.self)
        self = FredSourceKind(rawValue: word) ?? .unknown
    }
}

/// The closed vocabulary of source states the daemon publishes.
public enum FredSourceState: String, Codable, Equatable, CaseIterable {
    case live
    case checked
    case catchingUp = "catching_up"
    case liveOff    = "live_off"
    case stale
    case rateLimited = "rate_limited"
    case signedOut  = "signed_out"
    case notSetUp   = "not_set_up"
    case unknown

    public init(from decoder: Decoder) throws {
        let word = try decoder.singleValueContainer().decode(String.self)
        self = FredSourceState(rawValue: word) ?? .unknown
    }

    /// Live or checked: the source's numbers (counts, "0 unread") can be trusted.
    public var isHealthy: Bool { self == .live || self == .checked }
}

/// Why a source is in a state, where the state alone does not say (Slack's `signed_out`, `live_off` and
/// `not_set_up`). An unrecognised word is `.unknown`; no reason is `nil` on the status.
public enum FredStateReason: String, Codable, Equatable, CaseIterable {
    case signInEnded     = "sign_in_ended"
    case keychainDenied  = "keychain_denied"
    case socketModeOff   = "socket_mode_off"
    case appTokenInvalid = "app_token_invalid"
    case elsewhere
    case unsupported
    case unknown

    public init(from decoder: Decoder) throws {
        let word = try decoder.singleValueContainer().decode(String.self)
        self = FredStateReason(rawValue: word) ?? .unknown
    }
}

public struct FredSourceStatus: Codable, Equatable {
    public let source: FredSourceKind
    public let state: FredSourceState
    public let checkedAt: Date?
    public let retryAt: Date?
    public let failingAccounts: [String]
    public let hasData: Bool
    public let reason: FredStateReason?

    enum CodingKeys: String, CodingKey {
        case source, state, reason
        case checkedAt       = "checked_at"
        case retryAt         = "retry_at"
        case failingAccounts = "failing_accounts"
        case hasData         = "has_data"
    }

    public init(source: FredSourceKind, state: FredSourceState, checkedAt: Date? = nil, retryAt: Date? = nil,
                failingAccounts: [String] = [], hasData: Bool = false, reason: FredStateReason? = nil) {
        self.reason = reason
        self.source = source
        self.state = state
        self.checkedAt = checkedAt
        self.retryAt = retryAt
        self.failingAccounts = failingAccounts
        self.hasData = hasData
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        source          = try c.decodeIfPresent(FredSourceKind.self, forKey: .source) ?? .unknown
        state           = try c.decodeIfPresent(FredSourceState.self, forKey: .state) ?? .unknown
        checkedAt       = try c.decodeIfPresent(Date.self, forKey: .checkedAt)
        retryAt         = try c.decodeIfPresent(Date.self, forKey: .retryAt)
        failingAccounts = try c.decodeIfPresent([String].self, forKey: .failingAccounts) ?? []
        hasData         = try c.decodeIfPresent(Bool.self, forKey: .hasData) ?? false
        reason          = try c.decodeIfPresent(FredStateReason.self, forKey: .reason)
    }
}

public enum NeedsYouKind: String, Codable, Equatable, CaseIterable {
    case meetingSoon = "meeting_soon"
    case invite
    case unreadMail  = "unread_mail"
    case vipMail     = "vip_mail"
    case slackDm      = "slack_dm"
    case slackMention = "slack_mention"
    case slackThread  = "slack_thread"
    case unknown

    public init(from decoder: Decoder) throws {
        let word = try decoder.singleValueContainer().decode(String.self)
        self = NeedsYouKind(rawValue: word) ?? .unknown
    }
}

public struct NeedsYouRow: Codable, Equatable, Identifiable {
    public let id: String
    public let source: FredSourceKind
    public let kind: NeedsYouKind
    public let title: String
    public let from: String?
    public let at: Date?
    public let account: String?
    public let webLink: String?
    public let joinUrl: String?
    public let dimmed: Bool

    enum CodingKeys: String, CodingKey {
        case id, source, kind, title, from, at, account, dimmed
        case webLink = "web_link"
        case joinUrl = "join_url"
    }

    public init(id: String, source: FredSourceKind, kind: NeedsYouKind, title: String, from: String? = nil,
                at: Date? = nil, account: String? = nil, webLink: String? = nil, joinUrl: String? = nil,
                dimmed: Bool = false) {
        self.id = id
        self.source = source
        self.kind = kind
        self.title = title
        self.from = from
        self.at = at
        self.account = account
        self.webLink = webLink
        self.joinUrl = joinUrl
        self.dimmed = dimmed
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id      = try c.decode(String.self, forKey: .id)
        source  = try c.decodeIfPresent(FredSourceKind.self, forKey: .source) ?? .unknown
        kind    = try c.decodeIfPresent(NeedsYouKind.self, forKey: .kind) ?? .unknown
        title   = try c.decodeIfPresent(String.self, forKey: .title) ?? ""
        from    = try c.decodeIfPresent(String.self, forKey: .from)
        at      = try c.decodeIfPresent(Date.self, forKey: .at)
        account = try c.decodeIfPresent(String.self, forKey: .account)
        webLink = try c.decodeIfPresent(String.self, forKey: .webLink)
        joinUrl = try c.decodeIfPresent(String.self, forKey: .joinUrl)
        dimmed  = try c.decodeIfPresent(Bool.self, forKey: .dimmed) ?? false
    }
}

public enum NeedsYouSummary: String, Codable, Equatable {
    case clear
    case hasItems = "has_items"
    case unknown

    public init(from decoder: Decoder) throws {
        let word = try decoder.singleValueContainer().decode(String.self)
        self = NeedsYouSummary(rawValue: word) ?? .unknown
    }
}

/// Decodes one row or nothing, never throwing, so one bad row cannot fail the whole list.
private struct LossyNeedsYouRow: Decodable {
    let row: NeedsYouRow?
    init(from decoder: Decoder) throws { row = try? NeedsYouRow(from: decoder) }
}

public struct FredNeedsYouSnapshot: Codable, Equatable {
    /// Already in the daemon's order; the apps never re-sort or filter.
    public let rows: [NeedsYouRow]
    public let count: Int
    public let summary: NeedsYouSummary
    public let worst: FredSourceStatus?

    public init(rows: [NeedsYouRow], count: Int, summary: NeedsYouSummary, worst: FredSourceStatus? = nil) {
        self.rows = rows
        self.count = count
        self.summary = summary
        self.worst = worst
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        // A row without an id, or of an unusable shape, is skipped and the rest kept. A skipped row means
        // the list is not known to be empty, so `clear` is never carried through (count and summary are
        // the daemon's own fields and still say what it said).
        let lossy = try c.decodeIfPresent([LossyNeedsYouRow].self, forKey: .rows) ?? []
        rows    = lossy.compactMap(\.row)
        count   = try c.decodeIfPresent(Int.self, forKey: .count) ?? rows.count
        let declared = try c.decodeIfPresent(NeedsYouSummary.self, forKey: .summary) ?? .unknown
        summary = (rows.count < lossy.count && declared == .clear) ? .unknown : declared
        worst   = try c.decodeIfPresent(FredSourceStatus.self, forKey: .worst)
    }

    enum CodingKeys: String, CodingKey { case rows, count, summary, worst }
}
