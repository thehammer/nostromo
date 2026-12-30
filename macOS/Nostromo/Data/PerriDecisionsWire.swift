import Foundation

// Perri's review decisions and her headless run (`perri_decisions_v1`, `perri_run_v1`; this Mac's own daemon,
// operator app only). The wire is the daemon's (`docs/perri-decisions.md`, goldens in
// `tests/fixtures/perri_decisions/`). Every enum decodes a word it does not know to `unknown` and never fails the
// frame: the daemon may add a state or an answer, and the app must keep working. An unknown answer is never offered
// as a button; an unknown state is shown as such.

/// An enum that reads a word it does not know as `fallback`.
protocol PerriWireWord: RawRepresentable, Decodable where RawValue == String {
    static var fallback: Self { get }
}

extension PerriWireWord {
    init(from decoder: Decoder) throws {
        let word = try decoder.singleValueContainer().decode(String.self)
        self = Self(rawValue: word) ?? Self.fallback
    }
}

enum PerriRecommendation: String, PerriWireWord, Equatable {
    case approve, requestChanges = "request_changes", comment, discuss, skip, unknown
    static var fallback: PerriRecommendation { .unknown }
}

enum PerriDecisionKind: String, PerriWireWord, Equatable {
    case single, batch, unknown
    static var fallback: PerriDecisionKind { .unknown }
}

enum PerriDecisionState: String, PerriWireWord, Equatable {
    case open, posting, posted, notPosted = "not_posted", left, stale
    case answeredOnGithub = "answered_on_github", unknown
    static var fallback: PerriDecisionState { .unknown }
}

/// An answer the daemon offers or the operator gave. `leave` is never a button on the Mac.
enum PerriAnswer: String, PerriWireWord, Encodable, Equatable {
    case approve, requestChanges = "request_changes", leave, unknown
    static var fallback: PerriAnswer { .unknown }
}

enum PerriConfidence: String, PerriWireWord, Equatable {
    case high, medium, low, unknown
    static var fallback: PerriConfidence { .unknown }
}

enum PerriBatchLabel: String, PerriWireWord, Equatable {
    case dependencyBumps = "dependency_bumps", trivialChanges = "trivial_changes", cleanPrs = "clean_prs", unknown
    static var fallback: PerriBatchLabel { .unknown }
}

/// Why auto mode did not post an open decision.
enum PerriAutoSkip: String, PerriWireWord, Equatable {
    case ownPr = "own_pr", repoNotAllowed = "repo_not_allowed", recommendation
    case lowConfidence = "low_confidence", checksIncomplete = "checks_incomplete"
    case commandsDenied = "commands_denied", secretInDraft = "secret_in_draft", batchMember = "batch_member"
    case ciNotGreen = "ci_not_green", turnedOff = "turned_off", rateLimit = "rate_limit", workHost = "work_host"
    case identityChanged = "identity_changed", alreadyReviewed = "already_reviewed"
    case unsafeText = "unsafe_text", authorNotTrusted = "author_not_trusted", unknown
    static var fallback: PerriAutoSkip { .unknown }
}

/// Who answered a decision, or started a run.
enum PerriActorKind: String, PerriWireWord, Equatable {
    case mac, device, github, auto, unknown
    static var fallback: PerriActorKind { .unknown }
}

/// Why a decision was not posted (`outcome.reason`).
enum PerriNotPostedReason: String, PerriWireWord, Equatable {
    case headMoved = "head_moved", prClosed = "pr_closed", ownPr = "own_pr", anchorGone = "anchor_gone"
    case githubUnreachable = "github_unreachable", githubRefused = "github_refused", rateLimited = "rate_limited"
    case outcomeUnknown = "outcome_unknown", turnedOff = "turned_off", ciNotGreen = "ci_not_green"
    case identityChanged = "identity_changed", unknown
    static var fallback: PerriNotPostedReason { .unknown }
}

enum PerriRunState: String, PerriWireWord, Equatable {
    case queued, running, done, failed, unknown
    static var fallback: PerriRunState { .unknown }
}

enum PerriRunFailure: String, PerriWireWord, Equatable {
    case githubUnreachable = "github_unreachable", claudeUnavailable = "claude_unavailable"
    case perriStopped = "perri_stopped", perriDisabled = "perri_disabled", unknown
    static var fallback: PerriRunFailure { .unknown }
}

enum PerriStopDetail: String, PerriWireWord, Equatable {
    case sessionDied = "session_died", daemonRestarted = "daemon_restarted", timedOut = "timed_out"
    case spendCap = "spend_cap", stoppedOnMac = "stopped_on_mac", unknown
    static var fallback: PerriStopDetail { .unknown }
}

extension KeyedDecodingContainer {
    /// The value at `key`, or `fallback` when the daemon left it out.
    fileprivate func decode<T: Decodable>(_ type: T.Type, forKey key: Key, default fallback: T) throws -> T {
        try decodeIfPresent(type, forKey: key) ?? fallback
    }
}

// MARK: - Decisions

struct PerriActorWire: Decodable, Equatable {
    let kind: PerriActorKind
    let name: String

    init(kind: PerriActorKind, name: String) {
        self.kind = kind
        self.name = name
    }
}

struct PerriDecisionPrWire: Decodable, Equatable {
    let repo: String
    let number: Int
    let headSha: String
    let title: String
    let author: String
    let changedLines: Int?
    let ci: CiState
    let protected: Bool

    enum CodingKeys: String, CodingKey {
        case repo, number, headSha = "head_sha", title, author, changedLines = "changed_lines", ci, protected
    }

    init(repo: String, number: Int, headSha: String = "", title: String, author: String, changedLines: Int? = nil,
         ci: CiState = .unknown, protected: Bool = false) {
        self.repo = repo
        self.number = number
        self.headSha = headSha
        self.title = title
        self.author = author
        self.changedLines = changedLines
        self.ci = ci
        self.protected = protected
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        repo = try c.decode(String.self, forKey: .repo)
        number = try c.decode(Int.self, forKey: .number)
        headSha = try c.decode(String.self, forKey: .headSha, default: "")
        title = try c.decode(String.self, forKey: .title, default: "")
        author = try c.decode(String.self, forKey: .author, default: "")
        changedLines = try c.decodeIfPresent(Int.self, forKey: .changedLines)
        ci = CiState.from(ciStateString: try c.decodeIfPresent(String.self, forKey: .ci))
        protected = try c.decode(Bool.self, forKey: .protected, default: false)
    }
}

struct PerriDraftCommentWire: Decodable, Equatable {
    let path: String
    let line: Int
    /// `left` or `right`, as the daemon wrote it.
    let side: String
    let body: String

    init(path: String, line: Int, side: String, body: String) {
        self.path = path
        self.line = line
        self.side = side
        self.body = body
    }
}

struct PerriDraftWire: Decodable, Equatable {
    let event: PerriAnswer
    let body: String
    let comments: [PerriDraftCommentWire]

    init(event: PerriAnswer, body: String, comments: [PerriDraftCommentWire] = []) {
        self.event = event
        self.body = body
        self.comments = comments
    }

    enum CodingKeys: String, CodingKey { case event, body, comments }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        event = try c.decode(PerriAnswer.self, forKey: .event, default: .unknown)
        body = try c.decode(String.self, forKey: .body, default: "")
        comments = try c.decode([PerriDraftCommentWire].self, forKey: .comments, default: [])
    }
}

struct PerriDecisionCountsWire: Decodable, Equatable {
    let blocking: Int
    let minor: Int
    let nit: Int

    init(blocking: Int = 0, minor: Int = 0, nit: Int = 0) {
        self.blocking = blocking
        self.minor = minor
        self.nit = nit
    }

    enum CodingKeys: String, CodingKey { case blocking, minor, nit }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        blocking = try c.decode(Int.self, forKey: .blocking, default: 0)
        minor = try c.decode(Int.self, forKey: .minor, default: 0)
        nit = try c.decode(Int.self, forKey: .nit, default: 0)
    }
}

struct PerriAnsweredWire: Decodable, Equatable {
    let by: PerriActorWire
    let answer: PerriAnswer
    let at: Date?
    let grantId: String?

    enum CodingKeys: String, CodingKey { case by, answer, at, grantId = "grant_id" }

    init(by: PerriActorWire, answer: PerriAnswer, at: Date? = nil, grantId: String? = nil) {
        self.by = by
        self.answer = answer
        self.at = at
        self.grantId = grantId
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        by = try c.decode(PerriActorWire.self, forKey: .by)
        answer = try c.decode(PerriAnswer.self, forKey: .answer, default: .unknown)
        at = PerriWireDate.parse(try c.decodeIfPresent(String.self, forKey: .at))
        grantId = try c.decodeIfPresent(String.self, forKey: .grantId)
    }
}

struct PerriOutcomeWire: Decodable, Equatable {
    let reason: PerriNotPostedReason?
    let reviewIds: [Int]

    enum CodingKeys: String, CodingKey { case reason, reviewIds = "review_ids" }

    init(reason: PerriNotPostedReason? = nil, reviewIds: [Int] = []) {
        self.reason = reason
        self.reviewIds = reviewIds
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        reason = try c.decodeIfPresent(PerriNotPostedReason.self, forKey: .reason)
        reviewIds = try c.decode([Int].self, forKey: .reviewIds, default: [])
    }
}

struct PerriDecisionWire: Decodable, Equatable, Identifiable {
    let id: String
    let kind: PerriDecisionKind
    let prs: [PerriDecisionPrWire]
    let recommendation: PerriRecommendation
    let confidence: PerriConfidence
    let checksIncomplete: Bool
    let deniedCommands: Int
    let draftSecret: Bool
    let autoSkip: PerriAutoSkip?
    let counts: PerriDecisionCountsWire
    let reasoning: String
    let reasoningRedacted: Bool
    let draft: PerriDraftWire?
    let batchLabel: PerriBatchLabel?
    let state: PerriDecisionState
    let answered: PerriAnsweredWire?
    let outcome: PerriOutcomeWire?
    /// The answers the daemon offers now, in its order (`leave` included; the Mac does not show it).
    let answers: [PerriAnswer]
    let offeredAtMs: Int64
    let createdAt: Date?
    let endedAt: Date?

    enum CodingKeys: String, CodingKey {
        case id, kind, prs, recommendation, confidence, counts, reasoning, draft, state, answered, outcome, answers
        case checksIncomplete = "checks_incomplete", deniedCommands = "denied_commands"
        case draftSecret = "draft_secret", autoSkip = "auto_skip", reasoningRedacted = "reasoning_redacted"
        case batchLabel = "batch_label", offeredAtMs = "offered_at_ms", createdAt = "created_at", endedAt = "ended_at"
    }

    init(id: String, kind: PerriDecisionKind = .single, prs: [PerriDecisionPrWire],
         recommendation: PerriRecommendation, confidence: PerriConfidence = .high, checksIncomplete: Bool = false,
         deniedCommands: Int = 0, draftSecret: Bool = false, autoSkip: PerriAutoSkip? = nil,
         counts: PerriDecisionCountsWire = PerriDecisionCountsWire(), reasoning: String = "",
         reasoningRedacted: Bool = false, draft: PerriDraftWire? = nil, batchLabel: PerriBatchLabel? = nil,
         state: PerriDecisionState = .open, answered: PerriAnsweredWire? = nil, outcome: PerriOutcomeWire? = nil,
         answers: [PerriAnswer] = [], offeredAtMs: Int64 = 0, createdAt: Date? = nil, endedAt: Date? = nil) {
        self.id = id
        self.kind = kind
        self.prs = prs
        self.recommendation = recommendation
        self.confidence = confidence
        self.checksIncomplete = checksIncomplete
        self.deniedCommands = deniedCommands
        self.draftSecret = draftSecret
        self.autoSkip = autoSkip
        self.counts = counts
        self.reasoning = reasoning
        self.reasoningRedacted = reasoningRedacted
        self.draft = draft
        self.batchLabel = batchLabel
        self.state = state
        self.answered = answered
        self.outcome = outcome
        self.answers = answers
        self.offeredAtMs = offeredAtMs
        self.createdAt = createdAt
        self.endedAt = endedAt
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        kind = try c.decode(PerriDecisionKind.self, forKey: .kind, default: .unknown)
        prs = try c.decode([PerriDecisionPrWire].self, forKey: .prs, default: [])
        recommendation = try c.decode(PerriRecommendation.self, forKey: .recommendation, default: .unknown)
        // A confidence this app cannot read is shown as the lowest, never as "high".
        confidence = try c.decode(PerriConfidence.self, forKey: .confidence, default: .unknown)
        checksIncomplete = try c.decode(Bool.self, forKey: .checksIncomplete, default: false)
        deniedCommands = try c.decode(Int.self, forKey: .deniedCommands, default: 0)
        draftSecret = try c.decode(Bool.self, forKey: .draftSecret, default: false)
        autoSkip = try c.decodeIfPresent(PerriAutoSkip.self, forKey: .autoSkip)
        counts = try c.decode(PerriDecisionCountsWire.self, forKey: .counts, default: PerriDecisionCountsWire())
        reasoning = try c.decode(String.self, forKey: .reasoning, default: "")
        reasoningRedacted = try c.decode(Bool.self, forKey: .reasoningRedacted, default: false)
        draft = try c.decodeIfPresent(PerriDraftWire.self, forKey: .draft)
        batchLabel = try c.decodeIfPresent(PerriBatchLabel.self, forKey: .batchLabel)
        state = try c.decode(PerriDecisionState.self, forKey: .state, default: .unknown)
        answered = try c.decodeIfPresent(PerriAnsweredWire.self, forKey: .answered)
        outcome = try c.decodeIfPresent(PerriOutcomeWire.self, forKey: .outcome)
        answers = try c.decode([PerriAnswer].self, forKey: .answers, default: [])
        offeredAtMs = try c.decode(Int64.self, forKey: .offeredAtMs, default: 0)
        createdAt = PerriWireDate.parse(try c.decodeIfPresent(String.self, forKey: .createdAt))
        endedAt = PerriWireDate.parse(try c.decodeIfPresent(String.self, forKey: .endedAt))
    }
}

/// `perri_decisions`: the list, in answer to `perri_decisions_get` (`requestId`) or pushed on a change (none).
/// A decision that cannot be read is dropped, never the list.
struct PerriDecisionsFrame: Decodable, Equatable {
    let requestId: String?
    let decisions: [PerriDecisionWire]

    enum CodingKeys: String, CodingKey { case requestId = "request_id", decisions }

    init(requestId: String? = nil, decisions: [PerriDecisionWire]) {
        self.requestId = requestId
        self.decisions = decisions
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        requestId = try c.decodeIfPresent(String.self, forKey: .requestId)
        var list = try c.nestedUnkeyedContainer(forKey: .decisions)
        var out: [PerriDecisionWire] = []
        while !list.isAtEnd {
            // A failed decode does not move past a `null`: take it first, or the loop never ends.
            if (try? list.decodeNil()) == true { continue }
            if let one = try? list.decode(PerriDecisionWire.self) { out.append(one) } else { _ = try? list.decode(PerriSkip.self) }
        }
        decisions = out
    }
}

private struct PerriSkip: Decodable {}

/// The answer to `perri_decision_answer` (`result.code`).
enum PerriAnswerResult: Equatable {
    case accepted
    case answeredElsewhere(by: PerriActorWire, answer: PerriAnswer)
    case notOffered, stale, notOpen, notOperatorApp, saveFailed
    /// A code this app does not know.
    case unknown
    /// This app's own, never on the wire: the answer did not reach the daemon.
    case notSent
    /// This app's own: the decision was no longer the one shown, so the answer was not sent.
    case changedSinceShown
}

struct PerriDecisionAnswerResultWire: Decodable, Equatable {
    let requestId: String
    let decisionId: String
    let result: PerriAnswerResult

    enum CodingKeys: String, CodingKey { case requestId = "request_id", decisionId = "decision_id", result }
    enum ResultKeys: String, CodingKey { case code, by, answer }

    init(requestId: String, decisionId: String, result: PerriAnswerResult) {
        self.requestId = requestId
        self.decisionId = decisionId
        self.result = result
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        requestId = try c.decode(String.self, forKey: .requestId, default: "")
        decisionId = try c.decode(String.self, forKey: .decisionId)
        let r = try c.nestedContainer(keyedBy: ResultKeys.self, forKey: .result)
        switch try r.decodeIfPresent(String.self, forKey: .code) {
        case "accepted": result = .accepted
        case "answered_elsewhere":
            let by = try r.decode(PerriActorWire.self, forKey: .by)
            let answer = try r.decode(PerriAnswer.self, forKey: .answer, default: .unknown)
            result = .answeredElsewhere(by: by, answer: answer)
        case "not_offered": result = .notOffered
        case "stale": result = .stale
        case "not_open": result = .notOpen
        case "not_operator_app": result = .notOperatorApp
        case "save_failed": result = .saveFailed
        default: result = .unknown
        }
    }
}

// MARK: - The run

struct PerriRunWire: Decodable, Equatable {
    let runId: String
    let state: PerriRunState
    let failure: PerriRunFailure?
    let stopDetail: PerriStopDetail?
    let startedBy: PerriActorWire
    let startedAtMs: Int64
    let updatedAtMs: Int64
    let endedAtMs: Int64?
    let total: Int
    let reviewed: Int
    let decided: Int
    let leftForHost: Int
    let waiting: Int

    enum CodingKeys: String, CodingKey {
        case runId = "run_id", state, failure, stopDetail = "stop_detail", startedBy = "started_by"
        case startedAtMs = "started_at_ms", updatedAtMs = "updated_at_ms", endedAtMs = "ended_at_ms"
        case total, reviewed, decided, leftForHost = "left_for_host", waiting
    }

    init(runId: String = "run", state: PerriRunState, failure: PerriRunFailure? = nil, stopDetail: PerriStopDetail? = nil,
         startedBy: PerriActorWire, startedAtMs: Int64 = 0,
         updatedAtMs: Int64 = 0, endedAtMs: Int64? = nil, total: Int = 0, reviewed: Int = 0, decided: Int = 0,
         leftForHost: Int = 0, waiting: Int = 0) {
        self.runId = runId
        self.state = state
        self.failure = failure
        self.stopDetail = stopDetail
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

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        runId = try c.decode(String.self, forKey: .runId)
        state = try c.decode(PerriRunState.self, forKey: .state, default: .unknown)
        failure = try c.decodeIfPresent(PerriRunFailure.self, forKey: .failure)
        stopDetail = try c.decodeIfPresent(PerriStopDetail.self, forKey: .stopDetail)
        startedBy = try c.decode(PerriActorWire.self, forKey: .startedBy, default: PerriActorWire(kind: .unknown, name: ""))
        startedAtMs = try c.decode(Int64.self, forKey: .startedAtMs, default: 0)
        updatedAtMs = try c.decode(Int64.self, forKey: .updatedAtMs, default: 0)
        endedAtMs = try c.decodeIfPresent(Int64.self, forKey: .endedAtMs)
        total = try c.decode(Int.self, forKey: .total, default: 0)
        reviewed = try c.decode(Int.self, forKey: .reviewed, default: 0)
        decided = try c.decode(Int.self, forKey: .decided, default: 0)
        leftForHost = try c.decode(Int.self, forKey: .leftForHost, default: 0)
        waiting = try c.decode(Int.self, forKey: .waiting, default: 0)
    }
}

/// `perri_run_state`: the current or last run (`run`), nil when there has been none.
struct PerriRunStateFrame: Decodable, Equatable {
    let requestId: String?
    let run: PerriRunWire?

    enum CodingKeys: String, CodingKey { case requestId = "request_id", run }

    init(requestId: String? = nil, run: PerriRunWire?) {
        self.requestId = requestId
        self.run = run
    }
}

/// The answer to `perri_run_start` (`result.code`).
enum PerriRunStartResult: Equatable {
    case started(runId: String)
    case alreadyRunning(runId: String)
    case failed(PerriRunFailure)
    case notOperatorApp, saveFailed
    case unknown
}

struct PerriRunStartResultWire: Decodable, Equatable {
    let requestId: String
    let result: PerriRunStartResult

    enum CodingKeys: String, CodingKey { case requestId = "request_id", result }
    enum ResultKeys: String, CodingKey { case code, runId = "run_id", reason }

    init(requestId: String, result: PerriRunStartResult) {
        self.requestId = requestId
        self.result = result
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        requestId = try c.decode(String.self, forKey: .requestId, default: "")
        let r = try c.nestedContainer(keyedBy: ResultKeys.self, forKey: .result)
        switch try r.decodeIfPresent(String.self, forKey: .code) {
        case "started": result = .started(runId: try r.decode(String.self, forKey: .runId, default: ""))
        case "already_running": result = .alreadyRunning(runId: try r.decode(String.self, forKey: .runId, default: ""))
        case "failed": result = .failed(try r.decode(PerriRunFailure.self, forKey: .reason, default: .unknown))
        case "not_operator_app": result = .notOperatorApp
        case "save_failed": result = .saveFailed
        default: result = .unknown
        }
    }
}

// MARK: - Auto mode (`perri_auto_v1`; `docs/perri-auto-mode.md`)

/// Where Perri's auto mode stands on a Mac.
enum PerriAutoStatus: String, PerriWireWord, Equatable {
    case off, on, reconfirmDue = "reconfirm_due", tripped, lapsed, unavailable, unknown
    static var fallback: PerriAutoStatus { .unknown }
}

enum PerriAutoUnavailable: String, PerriWireWord, Equatable {
    case perriDisabled = "perri_disabled", noLogin = "no_login", unknown
    static var fallback: PerriAutoUnavailable { .unknown }
}

/// Why it turned itself off.
enum PerriAutoTrip: String, PerriWireWord, Equatable {
    case githubRefused = "github_refused", githubRateLimited = "github_rate_limited"
    case outcomeUnknown = "outcome_unknown", repeatedFailures = "repeated_failures", unknown
    static var fallback: PerriAutoTrip { .unknown }
}

enum PerriAutoLapse: String, PerriWireWord, Equatable {
    case notReconfirmed = "not_reconfirmed", identityChanged = "identity_changed", rulesChanged = "rules_changed"
    case unknown
    static var fallback: PerriAutoLapse { .unknown }
}

enum PerriAutoHostEgress: String, PerriWireWord, Equatable {
    case personal, work, standalone, unknown
    static var fallback: PerriAutoHostEgress { .unknown }
}

/// Whether an accepted Act iPhone or iPad could turn it on there, and if not why not.
enum PerriAutoDeviceArm: String, PerriWireWord, Equatable {
    case allowed, atMacOnly = "at_mac_only", switchedOff = "switched_off", perriOff = "perri_off"
    case notConfiguredAtMac = "not_configured_at_mac", unavailable, unknown
    static var fallback: PerriAutoDeviceArm { .unknown }
}

enum PerriAutoSetError: String, PerriWireWord, Equatable {
    case notOperatorApp = "not_operator_app", scopeChanged = "scope_changed", unavailable
    case saveFailed = "save_failed", unknown
    static var fallback: PerriAutoSetError { .unknown }
}

enum PerriAutoByKind: String, PerriWireWord, Equatable {
    case mac, device, local, trip, lapse, unknown
    static var fallback: PerriAutoByKind { .unknown }
}

/// Who turned it on or off. A work Mac's card names nobody (`name` is empty).
struct PerriAutoByWire: Decodable, Equatable {
    let kind: PerriAutoByKind
    let name: String
}

/// Auto mode on this Mac, in full.
struct PerriAutoStateWire: Decodable, Equatable {
    let state: PerriAutoStatus
    let whyUnavailable: PerriAutoUnavailable?
    let trip: PerriAutoTrip?
    let lapse: PerriAutoLapse?
    let armedAtMs, confirmedAtMs, reconfirmDueAtMs, lapsesAtMs, endedAtMs: Int64?
    let armedBy, endedBy: PerriAutoByWire?
    let postsSinceArmed: Int
    let lastPostAtMs: Int64?
    let rulesVersion: Int
    let scopeDigest: String
    let configuredAtMac: Bool
    let account: String
    let hostEgress: PerriAutoHostEgress
    let deviceArm: PerriAutoDeviceArm

    enum CodingKeys: String, CodingKey {
        case state, whyUnavailable = "why_unavailable", trip, lapse, armedAtMs = "armed_at_ms"
        case confirmedAtMs = "confirmed_at_ms", reconfirmDueAtMs = "reconfirm_due_at_ms", lapsesAtMs = "lapses_at_ms"
        case endedAtMs = "ended_at_ms", armedBy = "armed_by", endedBy = "ended_by"
        case postsSinceArmed = "posts_since_armed", lastPostAtMs = "last_post_at_ms", rulesVersion = "rules_version"
        case scopeDigest = "scope_digest", configuredAtMac = "configured_at_mac", account
        case hostEgress = "host_egress", deviceArm = "device_arm"
    }
}

/// `perri_auto_state`: a reply (`requestId`), or a change.
struct PerriAutoStateFrame: Decodable, Equatable {
    let requestId: String?
    let auto: PerriAutoStateWire?
    let error: PerriAutoSetError?

    enum CodingKeys: String, CodingKey { case requestId = "request_id", auto, error }
}

/// One line of what auto mode did. Which fields it has depends on `event`.
struct PerriAutoLogRowWire: Decodable, Equatable {
    let at: String
    let event: String
    let by: PerriAutoByWire?
    let repo: String?
    let number: Int?
    let head: String?
    let reviewEvent: PerriAnswer?
    let reviewId: Int64?
    let code: String?
    let reason: String?

    enum CodingKeys: String, CodingKey {
        case at, event, by, repo, number, head, reviewEvent = "review_event", reviewId = "review_id", code, reason
    }
}

/// `perri_auto_log_rows`, oldest first.
struct PerriAutoLogRowsFrame: Decodable, Equatable {
    let requestId: String
    let rows: [PerriAutoLogRowWire]

    enum CodingKeys: String, CodingKey { case requestId = "request_id", rows }
}

/// One Mac's auto mode as a card. Every `...Min` is milliseconds, floored to the minute.
struct PerriAutoCardWire: Decodable, Equatable {
    let state: PerriAutoStatus
    let whyUnavailable: PerriAutoUnavailable?
    let trip: PerriAutoTrip?
    let lapse: PerriAutoLapse?
    let sinceMin, confirmedMin, reconfirmDueMin, lapsesMin, endedMin: Int64?
    let armedBy, endedBy: PerriAutoByWire?
    let postsSinceArmed: Int
    let lastPostMin: Int64?
    let rulesVersion: Int
    let scopeDigest: String
    let deviceArm: PerriAutoDeviceArm

    enum CodingKeys: String, CodingKey {
        case state, whyUnavailable = "why_unavailable", trip, lapse, sinceMin = "since_min"
        case confirmedMin = "confirmed_min", reconfirmDueMin = "reconfirm_due_min", lapsesMin = "lapses_min"
        case endedMin = "ended_min", armedBy = "armed_by", endedBy = "ended_by"
        case postsSinceArmed = "posts_since_armed", lastPostMin = "last_post_min", rulesVersion = "rules_version"
        case scopeDigest = "scope_digest", deviceArm = "device_arm"
    }
}

/// `perri_auto_status`: the card of `host` (nil from this Mac's own daemon).
struct PerriAutoStatusFrame: Decodable, Equatable {
    let host: String?
    let auto: PerriAutoCardWire
}

// MARK: - What the Mac writes

struct ClientPerriDecisionsGet: Encodable {
    let type_ = "perri_decisions_get"
    let requestId: String
    enum CodingKeys: String, CodingKey { case type_ = "type", requestId = "request_id" }
}

struct ClientPerriDecisionAnswer: Encodable {
    let type_ = "perri_decision_answer"
    let requestId: String
    let decisionId: String
    let answer: PerriAnswer
    let operatorNonce: String
    enum CodingKeys: String, CodingKey {
        case type_ = "type", requestId = "request_id", decisionId = "decision_id", answer
        case operatorNonce = "operator_nonce"
    }
}

struct ClientPerriRunStart: Encodable {
    let type_ = "perri_run_start"
    let requestId: String
    let operatorNonce: String
    enum CodingKeys: String, CodingKey { case type_ = "type", requestId = "request_id", operatorNonce = "operator_nonce" }
}

struct ClientPerriRunStop: Encodable {
    let type_ = "perri_run_stop"
    let requestId: String
    enum CodingKeys: String, CodingKey { case type_ = "type", requestId = "request_id" }
}

struct ClientPerriRunGet: Encodable {
    let type_ = "perri_run_get"
    let requestId: String
    enum CodingKeys: String, CodingKey { case type_ = "type", requestId = "request_id" }
}

struct ClientPerriAutoGet: Encodable {
    let type_ = "perri_auto_get"
    let requestId: String
    enum CodingKeys: String, CodingKey { case type_ = "type", requestId = "request_id" }
}

/// On, kept on or off. `scopeDigest` and `operatorNonce` go with on and kept on only.
struct ClientPerriAutoSet: Encodable {
    let type_ = "perri_auto_set"
    let requestId: String
    let enabled: Bool
    let reconfirm: Bool
    let scopeDigest: String?
    let operatorNonce: String?
    enum CodingKeys: String, CodingKey {
        case type_ = "type", requestId = "request_id", enabled, reconfirm, scopeDigest = "scope_digest"
        case operatorNonce = "operator_nonce"
    }
}

struct ClientPerriAutoLog: Encodable {
    let type_ = "perri_auto_log"
    let requestId: String
    let sinceMs: Int64?
    let limit: Int
    enum CodingKeys: String, CodingKey { case type_ = "type", requestId = "request_id", sinceMs = "since_ms", limit }
}

// MARK: - Dates

enum PerriWireDate {
    private static let fraction: ISO8601DateFormatter = {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return f
    }()
    private static let basic = ISO8601DateFormatter()

    static func parse(_ text: String?) -> Date? {
        guard let text else { return nil }
        return basic.date(from: text) ?? fraction.date(from: text)
    }
}
