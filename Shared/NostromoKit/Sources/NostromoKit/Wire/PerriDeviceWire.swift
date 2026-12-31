// NostromoKit — PerriDeviceWire.swift
//
// `perri_device_state`: a personal Mac's Perri as its paired devices see it (the gate, the queue's size,
// the run and the decision cards). Mirrors `src/data/perri_decisions/device.rs`; the contract is
// `docs/perri-from-devices.md` and the golden is `tests/fixtures/act/server-perri-device-state.json`.
// The host is the frame's own (`HostedServerMsg.host`).
//
// A word this build does not know decodes to that enum's `unknown`. A decision card it cannot read costs
// that card, never the frame: a dropped frame would leave an old run on screen as if it were current.
//
// `perri_review_text` is the drafted review of one decision, sent only to the device that asked for it.
//
// `perri_auto_status` is one Mac's auto mode (work Macs too, with empty names). Contract:
// `docs/perri-auto-mode.md`, golden: `tests/fixtures/act/server-perri-auto-status.json`.
//
// The types carry `PerriDevice` in their names because the Mac app has its own `PerriRunState` and
// friends for its local wire, and its tests import both modules.

import Foundation

/// A closed wire word that decodes to `unknown` when this build does not know it.
public protocol PerriDeviceWord: RawRepresentable, Decodable where RawValue == String {
    static var unknown: Self { get }
}

extension PerriDeviceWord {
    public init(from decoder: Decoder) throws {
        self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .unknown
    }
}

// MARK: - The gate and the run

/// What the frame says of the Mac, whichever device reads it. Unknown is never open.
public enum PerriDeviceGate: String, PerriDeviceWord, Equatable {
    case open
    /// The Mac's "Perri from devices" switch is off.
    case switchedOff = "switched_off"
    /// Perri is not set up on the Mac.
    case perriOff = "perri_off"
    case unknown
}

public enum PerriDeviceRunState: String, PerriDeviceWord, Equatable {
    case queued, running, done, failed, unknown
}

/// Why a run failed.
public enum PerriDeviceRunFailure: String, PerriDeviceWord, Equatable {
    case githubUnreachable = "github_unreachable"
    case claudeUnavailable = "claude_unavailable"
    case perriStopped = "perri_stopped"
    case perriDisabled = "perri_disabled"
    case unknown
}

public enum PerriDeviceStarterKind: String, PerriDeviceWord, Equatable {
    case mac, device, unknown
}

public struct PerriDeviceRunStarter: Decodable, Equatable {
    public let kind: PerriDeviceStarterKind
    public let name: String

    public init(kind: PerriDeviceStarterKind, name: String) {
        self.kind = kind
        self.name = name
    }
}

public struct PerriDeviceRun: Decodable, Equatable {
    public let runId: String
    public let state: PerriDeviceRunState
    public let failure: PerriDeviceRunFailure?
    public let startedBy: PerriDeviceRunStarter
    public let startedAtMs: Int64
    public let updatedAtMs: Int64
    public let endedAtMs: Int64?
    public let total: Int
    public let reviewed: Int
    public let decided: Int
    public let leftForHost: Int
    public let waiting: Int

    enum CodingKeys: String, CodingKey {
        case runId = "run_id", state, failure, startedBy = "started_by", startedAtMs = "started_at_ms"
        case updatedAtMs = "updated_at_ms", endedAtMs = "ended_at_ms", total, reviewed, decided
        case leftForHost = "left_for_host", waiting
    }

    public init(runId: String, state: PerriDeviceRunState, failure: PerriDeviceRunFailure? = nil,
                startedBy: PerriDeviceRunStarter, startedAtMs: Int64, updatedAtMs: Int64, endedAtMs: Int64? = nil,
                total: Int = 0, reviewed: Int = 0, decided: Int = 0, leftForHost: Int = 0, waiting: Int = 0) {
        self.runId = runId
        self.state = state
        self.failure = failure
        self.startedBy = startedBy
        self.startedAtMs = startedAtMs
        self.updatedAtMs = updatedAtMs
        self.endedAtMs = endedAtMs
        self.total = total
        self.reviewed = reviewed
        self.decided = decided
        self.leftForHost = leftForHost
        self.waiting = waiting
    }
}

// MARK: - The decision cards

public enum PerriDeviceDecisionKind: String, PerriDeviceWord, Equatable {
    case single, batch, unknown
}

public enum PerriDeviceRecommendation: String, PerriDeviceWord, Equatable {
    case approve, comment, discuss, skip, unknown
    case requestChanges = "request_changes"
}

public enum PerriDeviceReviewEvent: String, PerriDeviceWord, Equatable {
    case approve, unknown
    case requestChanges = "request_changes"
}

public enum PerriDeviceTextWithheld: String, PerriDeviceWord, Equatable {
    case protected, secret, unknown
    case tooLong = "too_long"
}

public enum PerriDeviceDecisionState: String, PerriDeviceWord, Equatable {
    case open, posting, posted, left, stale, unknown
    case notPosted = "not_posted"
    case answeredOnGithub = "answered_on_github"
}

public enum PerriDeviceAnswer: String, PerriDeviceWord, Equatable {
    case approve, leave, unknown
    case requestChanges = "request_changes"
}

public enum PerriDeviceAnsweredByKind: String, PerriDeviceWord, Equatable {
    case mac, device, github, auto, unknown
}

/// Why auto mode did not post a decision.
public enum PerriDeviceAutoSkip: String, PerriDeviceWord, Equatable {
    case recommendation, unknown
    case ownPr = "own_pr"
    case repoNotAllowed = "repo_not_allowed"
    case lowConfidence = "low_confidence"
    case checksIncomplete = "checks_incomplete"
    case commandsDenied = "commands_denied"
    case secretInDraft = "secret_in_draft"
    case batchMember = "batch_member"
    case ciNotGreen = "ci_not_green"
    case turnedOff = "turned_off"
    case rateLimit = "rate_limit"
    case workHost = "work_host"
    case identityChanged = "identity_changed"
    case alreadyReviewed = "already_reviewed"
    case unsafeText = "unsafe_text"
    case authorNotTrusted = "author_not_trusted"
}

/// Why an answered decision was not posted.
public enum PerriDeviceNotPosted: String, PerriDeviceWord, Equatable {
    case unknown
    case headMoved = "head_moved"
    case prClosed = "pr_closed"
    case ownPr = "own_pr"
    case anchorGone = "anchor_gone"
    case githubUnreachable = "github_unreachable"
    case githubRefused = "github_refused"
    case rateLimited = "rate_limited"
    case outcomeUnknown = "outcome_unknown"
    case turnedOff = "turned_off"
    case ciNotGreen = "ci_not_green"
    case identityChanged = "identity_changed"
}

public enum PerriDeviceStaleReason: String, PerriDeviceWord, Equatable {
    case unknown
    case headMoved = "head_moved"
    case leftQueue = "left_queue"
}

public enum PerriDeviceBatchLabel: String, PerriDeviceWord, Equatable {
    case unknown
    case dependencyBumps = "dependency_bumps"
    case trivialChanges = "trivial_changes"
    case cleanPrs = "clean_prs"
}

public struct PerriDeviceCardPr: Decodable, Equatable {
    public let repo: String
    public let number: Int
    public let headSha: String
    public let title: String
    public let author: String
    public let changedLines: Int?
    public let ci: CiState
    public let protected: Bool

    enum CodingKeys: String, CodingKey {
        case repo, number, headSha = "head_sha", title, author, changedLines = "changed_lines", ci, protected
    }
}

public struct PerriDeviceCardCounts: Decodable, Equatable {
    public let blocking: Int
    public let minor: Int
    public let nit: Int
}

/// What a card says of the drafted review, never its text.
public struct PerriDeviceCardReview: Decodable, Equatable {
    public let event: PerriDeviceReviewEvent?
    public let hasText: Bool
    public let commentCount: Int
    public let textWithheld: PerriDeviceTextWithheld?

    enum CodingKeys: String, CodingKey {
        case event, hasText = "has_text", commentCount = "comment_count", textWithheld = "text_withheld"
    }
}

public struct PerriDeviceCardAnswered: Decodable, Equatable {
    public struct By: Decodable, Equatable {
        public let kind: PerriDeviceAnsweredByKind
        public let name: String
    }

    public let by: By
    public let answer: PerriDeviceAnswer
    public let atMs: Int64

    enum CodingKeys: String, CodingKey { case by, answer, atMs = "at_ms" }
}

/// One of Perri's decisions as a paired device is sent it (`PerriDecisionCard`).
public struct PerriDeviceDecisionCard: Decodable, Equatable, Identifiable {
    public let id: String
    public let nonce: String
    public let offeredAtMs: Int64
    public let kind: PerriDeviceDecisionKind
    public let recommendation: PerriDeviceRecommendation
    public let prs: [PerriDeviceCardPr]
    public let counts: PerriDeviceCardCounts
    public let reasoning: String
    public let reasoningWithheld: Bool
    public let review: PerriDeviceCardReview
    public let batchLabel: PerriDeviceBatchLabel?
    public let state: PerriDeviceDecisionState
    public let answered: PerriDeviceCardAnswered?
    public let autoSkip: PerriDeviceAutoSkip?
    public let notPosted: PerriDeviceNotPosted?
    public let staleReason: PerriDeviceStaleReason?
    public let answers: [PerriDeviceAnswer]
    /// The host's digest of the card. Only ever compared with the phone's own, never signed.
    public let cardDigest: String

    enum CodingKeys: String, CodingKey {
        case id, nonce, offeredAtMs = "offered_at_ms", kind, recommendation, prs, counts, reasoning
        case reasoningWithheld = "reasoning_withheld", review, batchLabel = "batch_label", state, answered
        case autoSkip = "auto_skip", notPosted = "not_posted", staleReason = "stale_reason", answers
        case cardDigest = "card_digest"
    }
}

// MARK: - The review text (sent only to the device that asked; never kept, never cached)

/// Which side of the diff a comment is on.
public enum PerriDeviceReviewSide: String, PerriDeviceWord, Equatable {
    case left, right, unknown
}

public struct PerriDeviceReviewComment: Decodable, Equatable {
    public let path: String
    public let line: Int
    public let side: PerriDeviceReviewSide
    public let body: String

    public init(path: String, line: Int, side: PerriDeviceReviewSide, body: String) {
        self.path = path
        self.line = line
        self.side = side
        self.body = body
    }
}

/// The review as it would be posted.
public struct PerriDeviceReviewText: Decodable, Equatable {
    public let event: PerriDeviceReviewEvent
    public let body: String
    public let comments: [PerriDeviceReviewComment]

    public init(event: PerriDeviceReviewEvent, body: String, comments: [PerriDeviceReviewComment]) {
        self.event = event
        self.body = body
        self.comments = comments
    }
}

/// Why the Mac sent no text.
public enum PerriDeviceReviewWithheld: String, PerriDeviceWord, Equatable {
    case protected, secret, unknown
    case tooLong = "too_long"
    case notOpen = "not_open"
    case perriOff = "perri_off"
    case notAccepted = "not_accepted"
}

/// `perri_review_text`: the answer to `perri_review_read`. The host is the frame's own.
public struct PerriDeviceReviewTextFrame: Decodable, Equatable {
    public let decisionId: String
    public let review: PerriDeviceReviewText?
    public let withheld: PerriDeviceReviewWithheld?

    enum CodingKeys: String, CodingKey { case decisionId = "decision_id", review, withheld }

    public init(decisionId: String, review: PerriDeviceReviewText?, withheld: PerriDeviceReviewWithheld?) {
        self.decisionId = decisionId
        self.review = review
        self.withheld = withheld
    }
}

// MARK: - The frame

public struct PerriDeviceState: Decodable, Equatable {
    public let gate: PerriDeviceGate
    /// PRs waiting on the Mac. 0 while the gate is not open: the Mac sends no count then.
    public let queueCount: Int
    public let run: PerriDeviceRun?
    public let decisions: [PerriDeviceDecisionCard]
    public let updatedAtMs: Int64

    enum CodingKeys: String, CodingKey {
        case gate, queueCount = "queue_count", run, decisions, updatedAtMs = "updated_at_ms"
    }

    public init(gate: PerriDeviceGate, queueCount: Int, run: PerriDeviceRun? = nil,
                decisions: [PerriDeviceDecisionCard] = [], updatedAtMs: Int64) {
        self.gate = gate
        self.queueCount = queueCount
        self.run = run
        self.decisions = decisions
        self.updatedAtMs = updatedAtMs
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        gate = try c.decode(PerriDeviceGate.self, forKey: .gate)
        queueCount = try c.decode(Int.self, forKey: .queueCount)
        run = try c.decodeIfPresent(PerriDeviceRun.self, forKey: .run)
        decisions = try c.decodeIfPresent([Readable<PerriDeviceDecisionCard>].self, forKey: .decisions)?
            .compactMap(\.value) ?? []
        updatedAtMs = try c.decode(Int64.self, forKey: .updatedAtMs)
    }

    /// An element of a list, or nil when this build cannot read it.
    private struct Readable<Value: Decodable>: Decodable {
        let value: Value?
        init(from decoder: Decoder) throws { value = try? Value(from: decoder) }
    }
}

// MARK: - Auto mode

/// Where Perri's auto mode stands on a Mac.
public enum PerriDeviceAutoState: String, PerriDeviceWord, Equatable {
    case off, on, tripped, lapsed, unavailable, unknown
    case reconfirmDue = "reconfirm_due"
}

public enum PerriDeviceAutoUnavailable: String, PerriDeviceWord, Equatable {
    case unknown
    case perriDisabled = "perri_disabled"
    case noLogin = "no_login"
}

/// Why it turned itself off.
public enum PerriDeviceAutoTrip: String, PerriDeviceWord, Equatable {
    case unknown
    case githubRefused = "github_refused"
    case githubRateLimited = "github_rate_limited"
    case outcomeUnknown = "outcome_unknown"
    case repeatedFailures = "repeated_failures"
}

public enum PerriDeviceAutoLapse: String, PerriDeviceWord, Equatable {
    case unknown
    case notReconfirmed = "not_reconfirmed"
    case identityChanged = "identity_changed"
    case rulesChanged = "rules_changed"
}

/// Whether an accepted Act device can turn it on there, and if not why not. Unknown is never allowed.
public enum PerriDeviceAutoArm: String, PerriDeviceWord, Equatable {
    case allowed, unavailable, unknown
    /// A work Mac, or one with no uplink: the primary included.
    case atMacOnly = "at_mac_only"
    case switchedOff = "switched_off"
    case perriOff = "perri_off"
    case notConfiguredAtMac = "not_configured_at_mac"
}

public enum PerriDeviceAutoByKind: String, PerriDeviceWord, Equatable {
    case mac, device, local, trip, lapse, unknown
}

/// Who turned it on or off. A work Mac names nobody (`name` is empty).
public struct PerriDeviceAutoBy: Decodable, Equatable {
    public let kind: PerriDeviceAutoByKind
    public let name: String

    public init(kind: PerriDeviceAutoByKind, name: String) {
        self.kind = kind
        self.name = name
    }
}

/// One Mac's auto mode. Every `...Min` is milliseconds, floored to the minute.
public struct PerriDeviceAutoCard: Decodable, Equatable {
    public let state: PerriDeviceAutoState
    public let whyUnavailable: PerriDeviceAutoUnavailable?
    public let trip: PerriDeviceAutoTrip?
    public let lapse: PerriDeviceAutoLapse?
    public let sinceMin, confirmedMin, reconfirmDueMin, lapsesMin, endedMin: Int64?
    public let armedBy, endedBy: PerriDeviceAutoBy?
    public let postsSinceArmed: Int
    public let lastPostMin: Int64?
    public let rulesVersion: Int
    public let scopeDigest: String
    public let deviceArm: PerriDeviceAutoArm

    enum CodingKeys: String, CodingKey {
        case state, whyUnavailable = "why_unavailable", trip, lapse, sinceMin = "since_min"
        case confirmedMin = "confirmed_min", reconfirmDueMin = "reconfirm_due_min", lapsesMin = "lapses_min"
        case endedMin = "ended_min", armedBy = "armed_by", endedBy = "ended_by"
        case postsSinceArmed = "posts_since_armed", lastPostMin = "last_post_min", rulesVersion = "rules_version"
        case scopeDigest = "scope_digest", deviceArm = "device_arm"
    }

    /// Posting now, whether or not it has to be kept on soon.
    var isOn: Bool { state == .on || state == .reconfirmDue }
}

/// `perri_auto_status`. The host is the frame's own (`HostedServerMsg.host`).
struct PerriDeviceAutoStatusFrame: Decodable {
    let auto: PerriDeviceAutoCard
}
