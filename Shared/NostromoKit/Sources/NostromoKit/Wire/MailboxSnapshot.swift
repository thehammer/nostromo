// NostromoKit — MailboxSnapshot.swift
//
// Wire types for Fred's mailbox state broadcast.
// Mirrors the Rust structs in `src/data/fred_mailbox.rs` and
// `src/data/graph_client.rs`, using snake_case CodingKeys to match
// the daemon's serde output.

import Foundation

// MARK: - DeviceFlowPrompt

/// Rendered when a Fred source needs sign-in: a browser sign-in
/// (`kind == "browser"`, Microsoft or Google loopback: the URL only works on the
/// daemon's Mac, and there is no code) or the Microsoft device flow
/// (`kind == "device_code"`: URL + code).
/// Mirrors `DeviceFlowPrompt` in `src/data/graph_client.rs`.
public struct DeviceFlowPrompt: Codable, Equatable {
    public let verificationUri: String
    public let userCode:        String
    public let expiresAt:       Date
    /// "device_code" or "browser". Older daemons omit it: decoded as "device_code".
    public let kind:            String
    /// The configured account label, in multi-account mode.
    public let account:         String?
    /// "microsoft" or "google", when the daemon says.
    public let provider:        String?
    /// Why the last sign-in failed, in plain English. Older daemons omit it.
    public let notice:          String?

    public var isBrowserSignIn: Bool { kind == "browser" }
    /// A Microsoft device-code prompt (URL + code). Anything else that is not a browser sign-in
    /// (an unknown `kind`, or a Google prompt claiming to be a device code) is not rendered as one.
    public var isDeviceCodeSignIn: Bool { kind == "device_code" && provider != "google" }

    enum CodingKeys: String, CodingKey {
        case verificationUri = "verification_uri"
        case userCode        = "user_code"
        case expiresAt       = "expires_at"
        case kind
        case account
        case provider
        case notice
    }

    public init(verificationUri: String, userCode: String, expiresAt: Date,
                kind: String = "device_code", account: String? = nil, provider: String? = nil,
                notice: String? = nil) {
        self.verificationUri = verificationUri
        self.userCode        = userCode
        self.expiresAt       = expiresAt
        self.kind            = kind
        self.account         = account
        self.provider        = provider
        self.notice          = notice
    }

    public init(from decoder: Decoder) throws {
        let c           = try decoder.container(keyedBy: CodingKeys.self)
        verificationUri = try c.decode(String.self, forKey: .verificationUri)
        userCode        = try c.decode(String.self, forKey: .userCode)
        expiresAt       = try c.decode(Date.self,   forKey: .expiresAt)
        kind            = try c.decodeIfPresent(String.self, forKey: .kind) ?? "device_code"
        account         = try c.decodeIfPresent(String.self, forKey: .account)
        provider        = try c.decodeIfPresent(String.self, forKey: .provider)
        notice          = try c.decodeIfPresent(String.self, forKey: .notice)
    }
}

// MARK: - Archive consent

/// Where the permission to change mail (archive) stands.
/// Mirrors `FredArchiveConsentStatus` in `src/data/fred_write_consent.rs`.
/// A word this client does not know is `unknown`, which is never granted.
public enum FredArchiveConsentStatus: String, Codable, Equatable, CaseIterable {
    case off
    case needsConsent          = "needs_consent"
    case granted
    case declined
    case adminApprovalRequired = "admin_approval_required"
    case unknown

    public init(from decoder: Decoder) throws {
        let word = try decoder.singleValueContainer().decode(String.self)
        self = FredArchiveConsentStatus(rawValue: word) ?? .unknown
    }
}

/// Archive consent as the daemon reports it in `fred_state`.
public struct FredArchiveConsentState: Codable, Equatable {
    public let status:  FredArchiveConsentStatus
    /// Set only while a sign-in waits for the user.
    public let prompt:  DeviceFlowPrompt?
    /// Plain English, safe to show.
    public let message: String?

    public init(status: FredArchiveConsentStatus, prompt: DeviceFlowPrompt? = nil,
                message: String? = nil) {
        self.status  = status
        self.prompt  = prompt
        self.message = message
    }
}

/// What the user can ask for.
public enum FredArchiveConsentAction: String, Encodable, Equatable {
    case enable
    case turnOff = "turn_off"
}

/// `fred_archive_consent`: start the archive sign-in, or turn archive off. The outcome
/// is the next `fred_state`.
public struct FredArchiveConsentRequest: Encodable, Equatable {
    public let action:        FredArchiveConsentAction
    public let operatorNonce: String?

    public init(action: FredArchiveConsentAction, operatorNonce: String? = nil) {
        self.action        = action
        self.operatorNonce = operatorNonce
    }

    enum CodingKeys: String, CodingKey {
        case type
        case action
        case operatorNonce = "operator_nonce"
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode("fred_archive_consent", forKey: .type)
        try c.encode(action, forKey: .action)
        try c.encodeIfPresent(operatorNonce, forKey: .operatorNonce)
    }
}

// MARK: - MailboxItem

/// A single email in the inbox snapshot.
/// Mirrors `MailboxItem` in `src/data/fred_mailbox.rs`.
public struct MailboxItem: Codable, Equatable, Identifiable {
    public let from:       String
    public let subject:    String
    public let receivedAt: Date?
    public let vip:        Bool
    public let isInvite:   Bool
    public let isRead:     Bool

    /// Stable derived identifier (no server-side id field).
    public var id: String {
        "\(from)|\(subject)|\(receivedAt?.timeIntervalSince1970 ?? 0)"
    }

    enum CodingKeys: String, CodingKey {
        case from
        case subject
        case receivedAt = "received_at"
        case vip
        case isInvite   = "is_invite"
        case isRead     = "is_read"
    }

    public init(from: String, subject: String, receivedAt: Date?,
                vip: Bool, isInvite: Bool, isRead: Bool) {
        self.from       = from
        self.subject    = subject
        self.receivedAt = receivedAt
        self.vip        = vip
        self.isInvite   = isInvite
        self.isRead     = isRead
    }
}

// MARK: - MailboxSnapshot

/// Full snapshot of the Fred mailbox, including auth-prompt when sign-in is needed.
/// Mirrors `MailboxSnapshot` in `src/data/fred_mailbox.rs`.
public struct MailboxSnapshot: Codable, Equatable {
    public let generatedAt:  Date?
    public let unreadCount:  Int
    public let items:        [MailboxItem]
    public let stale:        Bool
    public let error:        String?
    /// Present when Graph auth is required; `nil` when authenticated.
    public let authPrompt:   DeviceFlowPrompt?
    /// `nil` when the daemon does not support archive.
    public let archive:      FredArchiveConsentState?

    enum CodingKeys: String, CodingKey {
        case generatedAt = "generated_at"
        case unreadCount = "unread_count"
        case items
        case stale
        case error
        case authPrompt  = "auth_prompt"
        case archive
    }

    /// Custom decoder: mirrors the Rust `#[serde(default)]` annotations so that
    /// missing optional fields and missing collection fields all decode cleanly.
    public init(from decoder: Decoder) throws {
        let c       = try decoder.container(keyedBy: CodingKeys.self)
        generatedAt = try c.decodeIfPresent(Date.self,              forKey: .generatedAt)
        unreadCount = try c.decodeIfPresent(Int.self,               forKey: .unreadCount) ?? 0
        items       = try c.decodeIfPresent([MailboxItem].self,     forKey: .items)       ?? []
        stale       = try c.decodeIfPresent(Bool.self,              forKey: .stale)       ?? false
        error       = try c.decodeIfPresent(String.self,            forKey: .error)
        authPrompt  = try c.decodeIfPresent(DeviceFlowPrompt.self,  forKey: .authPrompt)
        archive     = try c.decodeIfPresent(FredArchiveConsentState.self, forKey: .archive)
    }

    public init(generatedAt: Date?, unreadCount: Int, items: [MailboxItem],
                stale: Bool, error: String?, authPrompt: DeviceFlowPrompt?,
                archive: FredArchiveConsentState? = nil) {
        self.generatedAt = generatedAt
        self.unreadCount = unreadCount
        self.items       = items
        self.stale       = stale
        self.error       = error
        self.authPrompt  = authPrompt
        self.archive     = archive
    }
}
