import Foundation
import NostromoKit

// Wire models for the Teri/Fred work views. Mirrors `src/data/work/model.rs`
// and the frames in `src/ipc/protocol.rs` (design contract §3/§4). Field names
// are snake_case on the wire; every optional field tolerates absence so an
// additive daemon change never breaks an older app. Dates are decoded by
// `NostromodClient`'s decoder (RFC 3339, with or without fractional seconds).

// MARK: - Source + state

/// Where a work item comes from.
enum WorkSource: String, Codable, CaseIterable, Hashable {
    case todos
    case repoDocs = "repo_docs"
    case jira
    case sentry
}

/// Health of one source. Unknown future states decode as `.error` so a newer
/// daemon never blanks the whole frame.
enum SourceState: String, Codable, Hashable {
    case loading
    case fresh
    case stale
    case notConfigured   = "not_configured"
    case unauthenticated
    case rateLimited     = "rate_limited"
    case empty
    case error

    init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = SourceState(rawValue: raw) ?? .error
    }
}

struct GroupError: Codable, Hashable {
    let group: String
    let reason: String
}

struct SourceStatus: Decodable, Hashable {
    let source: WorkSource
    let state: SourceState
    let updatedAt: Date?
    let reason: String?
    let retryAt: Date?
    let count: Int
    let groupErrors: [GroupError]
    /// True only when the daemon knows the list is whole (nothing cut at a cap, no
    /// unreadable or skipped item, no partial scan). Absent (an older daemon) is
    /// `false`: unknown never reads as complete. The Mac app only displays state;
    /// agents are what rely on it.
    let complete: Bool

    enum CodingKeys: String, CodingKey {
        case source, state, reason, count, complete
        case updatedAt   = "updated_at"
        case retryAt     = "retry_at"
        case groupErrors = "group_errors"
    }

    init(source: WorkSource, state: SourceState, updatedAt: Date? = nil, reason: String? = nil,
         retryAt: Date? = nil, count: Int = 0, groupErrors: [GroupError] = [], complete: Bool = false) {
        self.source = source; self.state = state; self.updatedAt = updatedAt
        self.reason = reason; self.retryAt = retryAt; self.count = count
        self.groupErrors = groupErrors; self.complete = complete
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        source      = try c.decode(WorkSource.self, forKey: .source)
        state       = try c.decode(SourceState.self, forKey: .state)
        updatedAt   = try c.decodeIfPresent(Date.self, forKey: .updatedAt)
        reason      = try c.decodeIfPresent(String.self, forKey: .reason)
        retryAt     = try c.decodeIfPresent(Date.self, forKey: .retryAt)
        count       = try c.decodeIfPresent(Int.self, forKey: .count) ?? 0
        groupErrors = try c.decodeIfPresent([GroupError].self, forKey: .groupErrors) ?? []
        complete    = try c.decodeIfPresent(Bool.self, forKey: .complete) ?? false
    }
}

// MARK: - Items

struct WorkPriority: Decodable, Hashable {
    let label: String
    /// 1 = most urgent.
    let rank: Int
}

/// Records that an item was sent to an agent focus or a Mother job.
struct SentMarker: Decodable, Hashable {
    /// `"focus"` or `"mother_job"`.
    let kind: String
    let targetId: String
    let label: String
    let createdAt: Date

    enum CodingKeys: String, CodingKey {
        case kind, label
        case targetId  = "target_id"
        case createdAt = "created_at"
    }
}

struct WorkItem: Decodable, Hashable, Identifiable {
    /// `todo:<id>` | `doc:<repo>:<path>` | `jira:<KEY>` | `sentry:<issue id>`.
    let id: String
    let source: WorkSource
    let kind: String
    let title: String
    let repo: String?
    let project: String?
    let status: String?
    /// Jira: `in_progress` | `to_do` | `other`.
    let statusCategory: String?
    let priority: WorkPriority?
    let severity: String?
    let environment: String?
    /// Sentry: `me`, `unassigned` (fresh unassigned errors), `unassigned_older` or `other` (see the daemon's `WorkItem.assignee`).
    let assignee: String?
    let createdAt: Date?
    let updatedAt: Date?
    /// Calendar date, `yyyy-MM-dd`, exactly as sent.
    let due: String?
    let url: String?
    let path: String?
    let metrics: [String: Int]
    let linked: [String]
    let searchText: String
    let sent: [SentMarker]
    /// Case- and diacritic-folded `title` + `searchText`, built once at decode
    /// time (off the main thread) so a keystroke filter is a cheap byte search.
    /// Not on the wire.
    let searchIndex: String

    enum CodingKeys: String, CodingKey {
        case id, source, kind, title, repo, project, status, priority, severity, environment, assignee
        case due, url, path, metrics, linked, sent
        case statusCategory = "status_category"
        case createdAt      = "created_at"
        case updatedAt      = "updated_at"
        case searchText     = "search_text"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id             = try c.decode(String.self, forKey: .id)
        source         = try c.decode(WorkSource.self, forKey: .source)
        kind           = try c.decode(String.self, forKey: .kind)
        title          = try c.decode(String.self, forKey: .title)
        repo           = try c.decodeIfPresent(String.self, forKey: .repo)
        project        = try c.decodeIfPresent(String.self, forKey: .project)
        status         = try c.decodeIfPresent(String.self, forKey: .status)
        statusCategory = try c.decodeIfPresent(String.self, forKey: .statusCategory)
        priority       = try c.decodeIfPresent(WorkPriority.self, forKey: .priority)
        severity       = try c.decodeIfPresent(String.self, forKey: .severity)
        environment    = try c.decodeIfPresent(String.self, forKey: .environment)
        assignee       = try c.decodeIfPresent(String.self, forKey: .assignee)
        createdAt      = try c.decodeIfPresent(Date.self, forKey: .createdAt)
        updatedAt      = try c.decodeIfPresent(Date.self, forKey: .updatedAt)
        due            = try c.decodeIfPresent(String.self, forKey: .due)
        url            = try c.decodeIfPresent(String.self, forKey: .url)
        path           = try c.decodeIfPresent(String.self, forKey: .path)
        metrics        = try c.decodeIfPresent([String: Int].self, forKey: .metrics) ?? [:]
        linked         = try c.decodeIfPresent([String].self, forKey: .linked) ?? []
        searchText     = try c.decodeIfPresent(String.self, forKey: .searchText) ?? ""
        sent           = try c.decodeIfPresent([SentMarker].self, forKey: .sent) ?? []
        searchIndex    = WorkQuery.searchIndex(title: title, searchText: searchText)
    }
}

// MARK: - Detail

struct WorkLink: Decodable, Hashable {
    let label: String
    let url: String
}

/// One ordered label/value row. Sent as a two-element JSON array.
struct WorkDetailField: Decodable, Hashable {
    let label: String
    let value: String

    init(label: String, value: String) { self.label = label; self.value = value }

    init(from decoder: Decoder) throws {
        var c = try decoder.unkeyedContainer()
        label = try c.decode(String.self)
        value = try c.decode(String.self)
    }
}

/// Detail for one work item, or a Fred mail / event.
struct WorkItemDetail: Decodable, Hashable {
    let itemId: String
    let title: String
    let fields: [WorkDetailField]
    let markdown: String
    let files: [String]
    let links: [WorkLink]

    enum CodingKeys: String, CodingKey {
        case title, fields, markdown, files, links
        case itemId = "item_id"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        itemId   = try c.decode(String.self, forKey: .itemId)
        title    = try c.decode(String.self, forKey: .title)
        fields   = try c.decodeIfPresent([WorkDetailField].self, forKey: .fields) ?? []
        markdown = try c.decodeIfPresent(String.self, forKey: .markdown) ?? ""
        files    = try c.decodeIfPresent([String].self, forKey: .files) ?? []
        links    = try c.decodeIfPresent([WorkLink].self, forKey: .links) ?? []
    }
}

// MARK: - Picks

struct Pick: Decodable, Hashable {
    let itemId: String
    let source: WorkSource
    let title: String
    let reason: String
    let doneSince: Bool

    enum CodingKeys: String, CodingKey {
        case source, title, reason
        case itemId    = "item_id"
        case doneSince = "done_since"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        itemId    = try c.decode(String.self, forKey: .itemId)
        source    = try c.decode(WorkSource.self, forKey: .source)
        title     = try c.decode(String.self, forKey: .title)
        reason    = try c.decode(String.self, forKey: .reason)
        doneSince = try c.decodeIfPresent(Bool.self, forKey: .doneSince) ?? false
    }
}

struct PicksSnapshot: Decodable, Hashable {
    let generatedAt: Date?
    let generating: Bool
    let unavailableSources: [WorkSource]
    let items: [Pick]
    let error: String?

    enum CodingKeys: String, CodingKey {
        case generating, items, error
        case generatedAt        = "generated_at"
        case unavailableSources = "unavailable_sources"
    }

    init(generatedAt: Date? = nil, generating: Bool = false, unavailableSources: [WorkSource] = [],
         items: [Pick] = [], error: String? = nil) {
        self.generatedAt = generatedAt; self.generating = generating
        self.unavailableSources = unavailableSources; self.items = items; self.error = error
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        generatedAt        = try c.decodeIfPresent(Date.self, forKey: .generatedAt)
        generating         = try c.decodeIfPresent(Bool.self, forKey: .generating) ?? false
        unavailableSources = try c.decodeIfPresent([WorkSource].self, forKey: .unavailableSources) ?? []
        items              = try c.decodeIfPresent([Pick].self, forKey: .items) ?? []
        error              = try c.decodeIfPresent(String.self, forKey: .error)
    }
}

// MARK: - Send to agent

/// Defaults shown in the "send to agent" sheet.
struct SendPreview: Decodable, Hashable {
    let itemId: String
    let agent: String
    let workingDirectory: String?
    let label: String
    /// The user's directive, pre-filled for the sheet to edit. Empty from a daemon that
    /// predates the split (it then fills in its own default when sent empty).
    let instruction: String
    /// What the agent is also given: the item's own text, rebuilt by the daemon at send
    /// time. Shown read-only; never sent back.
    let context: String
    let existing: [SentMarker]

    enum CodingKeys: String, CodingKey {
        case agent, label, instruction, context, existing
        case itemId           = "item_id"
        case workingDirectory = "working_directory"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        itemId           = try c.decode(String.self, forKey: .itemId)
        agent            = try c.decode(String.self, forKey: .agent)
        workingDirectory = try c.decodeIfPresent(String.self, forKey: .workingDirectory)
        label            = try c.decode(String.self, forKey: .label)
        instruction      = try c.decodeIfPresent(String.self, forKey: .instruction) ?? ""
        context          = try c.decode(String.self, forKey: .context)
        existing         = try c.decodeIfPresent([SentMarker].self, forKey: .existing) ?? []
    }
}

/// Result of a send (or a Fred seed).
struct SendOutcome: Decodable, Hashable {
    /// `"created"` | `"existing"` | `"mother_job"` | `"seeded"`.
    let kind: String
    let focusTag: String?
    let jobId: String?

    enum CodingKeys: String, CodingKey {
        case kind
        case focusTag = "focus_tag"
        case jobId    = "job_id"
    }
}

// MARK: - Targeted results

/// Machine-readable error plus a human-readable message.
struct WorkError: Decodable, Hashable, Error {
    let code: String
    let message: String

    static let timedOut = WorkError(code: "timed_out", message: "The daemon did not answer in time")
}

/// Outcome of a targeted request: `{"status":"ok","value":…}` or
/// `{"status":"err","value":{code,message}}`.
enum WorkResult<T: Decodable>: Decodable {
    case ok(T)
    case err(WorkError)

    enum CodingKeys: String, CodingKey { case status, value }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        switch try c.decode(String.self, forKey: .status) {
        case "ok":
            self = .ok(try c.decode(T.self, forKey: .value))
        default:
            self = .err(try c.decode(WorkError.self, forKey: .value))
        }
    }
}

extension WorkResult: Equatable where T: Equatable {}

// MARK: - Client → daemon frames

/// Parameters of a `work_send` frame.
struct WorkSendRequest: Equatable {
    let requestId: String
    let itemId: String
    /// `"focus"` or `"mother_job"`.
    let destination: String
    let agent: String
    let workingDirectory: String?
    let label: String
    /// The user's own words: the agent's directive. The item's text is not part of the
    /// request; the daemon rebuilds it by `itemId`.
    let instruction: String
    let allowDuplicate: Bool

    /// Is `other` the same send apart from its request id? A retry after a timeout reuses
    /// the id of the attempt it repeats only when nothing the user can edit changed.
    func isSameSend(as other: WorkSendRequest) -> Bool {
        itemId == other.itemId && destination == other.destination && agent == other.agent
            && workingDirectory == other.workingDirectory && label == other.label
            && instruction == other.instruction && allowDuplicate == other.allowDuplicate
    }
}

/// Why a Fred refresh was asked for.
enum FredRefreshReason: String, Codable, Equatable {
    case retry
    case opened
}

/// Every client → daemon frame added for the work views. Encodes to the wire
/// shape in `src/ipc/protocol.rs`; refused with `requires_secure_connection`
/// over TCP, so only the Unix-socket client sends these.
enum WorkClientMessage: Encodable, Equatable {
    case detailRequest(requestId: String, itemId: String)
    /// `fredSource` / `fredReason` name which Fred source to wake and why (`retry`: a button press;
    /// `opened`: Fred came on screen). Both are omitted from the wire when nil.
    case refresh(source: WorkSource?, fred: Bool, fredSource: FredSourceKind? = nil, fredReason: FredRefreshReason? = nil)
    case picksRefresh(reason: String)
    case sendPreviewRequest(requestId: String, itemId: String)
    case send(WorkSendRequest)
    case fredSeed(requestId: String, text: String)

    /// The wire `type` discriminator.
    var wireType: String {
        switch self {
        case .detailRequest:      return "work_detail_request"
        case .refresh:            return "work_refresh"
        case .picksRefresh:       return "picks_refresh"
        case .sendPreviewRequest: return "work_send_preview_request"
        case .send:               return "work_send"
        case .fredSeed:           return "fred_seed"
        }
    }

    private enum K: String, CodingKey {
        case type, source, fred, reason, text, destination, agent, label, instruction
        case fredSource       = "fred_source"
        case fredReason       = "fred_reason"
        case requestId        = "request_id"
        case itemId           = "item_id"
        case workingDirectory = "working_directory"
        case allowDuplicate   = "allow_duplicate"
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: K.self)
        try c.encode(wireType, forKey: .type)
        switch self {
        case .detailRequest(let requestId, let itemId),
             .sendPreviewRequest(let requestId, let itemId):
            try c.encode(requestId, forKey: .requestId)
            try c.encode(itemId, forKey: .itemId)
        case .refresh(let source, let fred, let fredSource, let fredReason):
            try c.encodeIfPresent(source, forKey: .source)
            try c.encode(fred, forKey: .fred)
            try c.encodeIfPresent(fredSource, forKey: .fredSource)
            try c.encodeIfPresent(fredReason, forKey: .fredReason)
        case .picksRefresh(let reason):
            try c.encode(reason, forKey: .reason)
        case .send(let r):
            try c.encode(r.requestId, forKey: .requestId)
            try c.encode(r.itemId, forKey: .itemId)
            try c.encode(r.destination, forKey: .destination)
            try c.encode(r.agent, forKey: .agent)
            try c.encodeIfPresent(r.workingDirectory, forKey: .workingDirectory)
            try c.encode(r.label, forKey: .label)
            try c.encode(r.instruction, forKey: .instruction)
            try c.encode(r.allowDuplicate, forKey: .allowDuplicate)
        case .fredSeed(let requestId, let text):
            try c.encode(requestId, forKey: .requestId)
            try c.encode(text, forKey: .text)
        }
    }
}

// MARK: - Slack sign-in and sign-out (Fred)

/// `slack_sign_in`: the two pasted tokens. They are secrets: neither this type's `description`,
/// `debugDescription` nor its mirror (`dump`, string interpolation of a reflected value) shows them, and
/// nothing here is logged. The operator nonce is the connection's, added by the client at send time.
struct SlackSignInRequest: Encodable, CustomStringConvertible, CustomDebugStringConvertible, CustomReflectable {
    let requestId: String
    let userToken: String
    let appToken: String?
    var operatorNonce: String?

    var description: String { "SlackSignInRequest(redacted)" }
    var debugDescription: String { description }
    var customMirror: Mirror { Mirror(self, children: [], displayStyle: .struct) }

    private enum K: String, CodingKey {
        case type
        case requestId     = "request_id"
        case userToken     = "user_token"
        case appToken      = "app_token"
        case operatorNonce = "operator_nonce"
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: K.self)
        try c.encode("slack_sign_in", forKey: .type)
        try c.encode(requestId, forKey: .requestId)
        try c.encode(userToken, forKey: .userToken)
        try c.encodeIfPresent(appToken, forKey: .appToken)
        try c.encodeIfPresent(operatorNonce, forKey: .operatorNonce)
    }
}

/// `slack_sign_out`.
struct SlackSignOutRequest: Encodable, Equatable {
    let requestId: String
    var operatorNonce: String?

    private enum K: String, CodingKey {
        case type
        case requestId     = "request_id"
        case operatorNonce = "operator_nonce"
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: K.self)
        try c.encode("slack_sign_out", forKey: .type)
        try c.encode(requestId, forKey: .requestId)
        try c.encodeIfPresent(operatorNonce, forKey: .operatorNonce)
    }
}

/// `slack_conversation_request`: the newest `limit` messages of a conversation (or a thread), or the page
/// older than `before`. Reading only: the daemon never marks anything read for it.
struct SlackConversationRequest: Encodable, Equatable {
    static let maxLimit = 50

    let requestId: String
    let conversation: String
    let threadTs: String?
    let before: String?
    let limit: Int
    var operatorNonce: String?

    init(requestId: String, conversation: String, threadTs: String? = nil, before: String? = nil,
         limit: Int = SlackConversationRequest.maxLimit, operatorNonce: String? = nil) {
        self.requestId = requestId; self.conversation = conversation; self.threadTs = threadTs
        self.before = before; self.limit = min(max(1, limit), Self.maxLimit); self.operatorNonce = operatorNonce
    }

    private enum K: String, CodingKey {
        case type, conversation, before, limit
        case requestId     = "request_id"
        case threadTs      = "thread_ts"
        case operatorNonce = "operator_nonce"
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: K.self)
        try c.encode("slack_conversation_request", forKey: .type)
        try c.encode(requestId, forKey: .requestId)
        try c.encode(conversation, forKey: .conversation)
        try c.encodeIfPresent(threadTs, forKey: .threadTs)
        try c.encodeIfPresent(before, forKey: .before)
        try c.encode(limit, forKey: .limit)
        try c.encodeIfPresent(operatorNonce, forKey: .operatorNonce)
    }
}

/// `slack_mark_read`: move the read cursor of a conversation (or, kept in Fred only, a thread) to `upToTs`.
struct SlackMarkReadRequest: Encodable, Equatable {
    let requestId: String
    let conversation: String
    let threadTs: String?
    let upToTs: String
    var operatorNonce: String?

    private enum K: String, CodingKey {
        case type, conversation
        case requestId     = "request_id"
        case threadTs      = "thread_ts"
        case upToTs        = "up_to_ts"
        case operatorNonce = "operator_nonce"
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: K.self)
        try c.encode("slack_mark_read", forKey: .type)
        try c.encode(requestId, forKey: .requestId)
        try c.encode(conversation, forKey: .conversation)
        try c.encodeIfPresent(threadTs, forKey: .threadTs)
        try c.encode(upToTs, forKey: .upToTs)
        try c.encodeIfPresent(operatorNonce, forKey: .operatorNonce)
    }
}

/// `fred_archive`: move one message to the Archive folder.
struct FredArchiveRequest: Encodable, Equatable {
    let requestId: String
    let messageId: String
    /// This Mac's clock when the person committed, in ms.
    let committedAtMs: Int64
    var operatorNonce: String?

    private enum K: String, CodingKey {
        case type
        case requestId     = "request_id"
        case messageId     = "message_id"
        case committedAtMs = "committed_at_ms"
        case operatorNonce = "operator_nonce"
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: K.self)
        try c.encode("fred_archive", forKey: .type)
        try c.encode(requestId, forKey: .requestId)
        try c.encode(messageId, forKey: .messageId)
        try c.encode(committedAtMs, forKey: .committedAtMs)
        try c.encodeIfPresent(operatorNonce, forKey: .operatorNonce)
    }
}

/// `fred_undo_archive`: move an archived message back.
struct FredUndoArchiveRequest: Encodable, Equatable {
    let requestId: String
    let messageId: String
    /// This Mac's clock when the person asked, in ms.
    let requestedAtMs: Int64
    var operatorNonce: String?

    private enum K: String, CodingKey {
        case type
        case requestId     = "request_id"
        case messageId     = "message_id"
        case requestedAtMs = "requested_at_ms"
        case operatorNonce = "operator_nonce"
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: K.self)
        try c.encode("fred_undo_archive", forKey: .type)
        try c.encode(requestId, forKey: .requestId)
        try c.encode(messageId, forKey: .messageId)
        try c.encode(requestedAtMs, forKey: .requestedAtMs)
        try c.encodeIfPresent(operatorNonce, forKey: .operatorNonce)
    }
}

/// `fred_archive_result`: how an archive or undo request ended. A repeat of one already being handled is `ok`,
/// which only means accepted.
struct FredArchiveResult: Decodable, Equatable {
    enum Op: String, Decodable {
        case archive, undo, unknown

        init(from decoder: Decoder) throws {
            let word = try decoder.singleValueContainer().decode(String.self)
            self = Op(rawValue: word) ?? .unknown
        }
    }

    /// Why it did not happen. `unknown` is a newer daemon's word.
    enum Reason: String, Decodable {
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
        case inArchiveFolder = "in_archive_folder"
        /// The message may be in the Inbox or the Archive folder; its row is back until the Inbox is read again.
        case unconfirmed
        case unknown

        init(from decoder: Decoder) throws {
            let word = try decoder.singleValueContainer().decode(String.self)
            self = Reason(rawValue: word) ?? .unknown
        }
    }

    let requestId: String
    let op: Op?
    let ok: Bool
    let reason: Reason?

    private enum CodingKeys: String, CodingKey {
        case requestId = "request_id"
        case op, ok, reason
    }
}

/// What a conversation request came back as: the messages, or the daemon's refusal.
enum SlackConversationOutcome {
    case frame(SlackConversationFrame)
    case refused(SlackResult)
}

/// Matches `slack_result` frames to the request that asked, by `request_id`. Each handler runs once, on
/// the main thread (the caller's). Pure: nothing here touches the socket.
final class SlackRequestRouter {
    private var pending: [String: (SlackResult) -> Void] = [:]
    private var pendingConversations: [String: (SlackConversationOutcome) -> Void] = [:]

    var pendingCount: Int { pending.count + pendingConversations.count }

    func register(requestId: String, completion: @escaping (SlackResult) -> Void) {
        pending[requestId] = completion
    }

    func registerConversation(requestId: String, completion: @escaping (SlackConversationOutcome) -> Void) {
        pendingConversations[requestId] = completion
    }

    /// Deliver `result` to the request it answers; a result nobody asked for is dropped.
    func deliver(_ result: SlackResult) {
        if let handler = pendingConversations.removeValue(forKey: result.requestId) {
            handler(.refused(result))
            return
        }
        guard let handler = pending.removeValue(forKey: result.requestId) else { return }
        handler(result)
    }

    /// Deliver a `slack_conversation` frame to the request it answers; one nobody asked for is dropped.
    func deliver(_ frame: SlackConversationFrame) {
        pendingConversations.removeValue(forKey: frame.requestId)?(.frame(frame))
    }

    /// Slack is signed out or not set up: nothing waiting for conversation content gets it any more.
    func dropConversations() { pendingConversations = [:] }

    /// The request never left, or the connection dropped before it was answered: refuse it with `reason`.
    func fail(requestId: String, op: SlackOp, reason: SlackRefusal) {
        deliver(SlackResult(requestId: requestId, op: op, ok: false, reason: reason))
    }

    func failAll(reason: SlackRefusal) {
        let all = pending
        let conversations = pendingConversations
        pending = [:]
        pendingConversations = [:]
        for (id, handler) in all { handler(SlackResult(requestId: id, op: .unknown, ok: false, reason: reason)) }
        for (id, handler) in conversations {
            handler(.refused(SlackResult(requestId: id, op: .conversation, ok: false, reason: reason)))
        }
    }
}
