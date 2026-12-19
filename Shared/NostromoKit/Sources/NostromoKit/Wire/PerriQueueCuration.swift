// NostromoKit — PerriQueueCuration.swift
//
// Wire types for the curated Perri queue: the groups, the reason chips, the manual states and the
// counts and revision the daemon computes. Mirrors `src/data/perri_curation/mod.rs` and the
// `curation` / `queue_hidden` fields of `PerriState` (`src/ipc/protocol.rs`).
//
// Every enum is closed on the wire and decodes a word it does not know to `.unknown`, as `CiState`
// does, so an older client never fails on a newer daemon's frame. `.unknown` is **shown** (a client
// treats a row it cannot place as one that needs the operator) and is **worded neutrally**
// (`PerriQueueWording`), never as the raw string.

import Foundation

// MARK: - Closed vocabularies

/// Where a queue row sits. Mirrors `QueueGroup`.
public enum QueueGroup: String, Codable, Equatable, CaseIterable {
    case needsYou        = "needs_you"
    case bumpsReady      = "bumps_ready"
    case awaitingAuthor  = "awaiting_author"
    case approvedReplies = "approved_replies"
    case held
    case deferred
    case ignored
    case ciNotReady      = "ci_not_ready"
    case unknown

    public init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = QueueGroup(rawValue: raw) ?? .unknown
    }
}

/// The one reason chip a row carries. Mirrors `QueueReason` (the PerriState frame's `reason`).
public enum QueueReason: String, Codable, Equatable, CaseIterable {
    case reviewRequested         = "review_requested"
    case reviewRequestedAgain    = "review_requested_again"
    case newPr                   = "new_pr"
    case authorReplied           = "author_replied"
    case newCommits              = "new_commits"
    case reviewDismissed         = "review_dismissed"
    case mentionedYou            = "mentioned_you"
    case readyAgain              = "ready_again"
    case bumpReady               = "bump_ready"
    case waitingChangesRequested = "waiting_changes_requested"
    case waitingCommented        = "waiting_commented"
    case heldRuleMajor           = "held_rule_major"
    case heldRuleActions         = "held_rule_actions"
    case heldRuleOurCommits      = "held_rule_our_commits"
    case heldRuleUnknownUpdate   = "held_rule_unknown_update"
    case newTargetVersion        = "new_target_version"
    case checksFailing           = "checks_failing"
    case checksRunning           = "checks_running"
    case factsMissing            = "facts_missing"
    case manualHold              = "manual_hold"
    case manualDefer             = "manual_defer"
    case manualIgnore            = "manual_ignore"
    case shownByHand             = "shown_by_hand"
    case unknown

    public init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = QueueReason(rawValue: raw) ?? .unknown
    }
}

/// Whether another human reviewed after the operator's last review. Mirrors `AlsoReviewed`.
public enum AlsoReviewed: String, Codable, Equatable, CaseIterable {
    case none
    case reviewed
    case changesRequested = "changes_requested"
    case unknown

    public init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = AlsoReviewed(rawValue: raw) ?? .unknown
    }
}

/// The operator's newest verdict on the PR. Mirrors `MyVerdict`.
public enum MyVerdict: String, Codable, Equatable, CaseIterable {
    case approved
    case changesRequested = "changes_requested"
    case commented
    case none
    case unknown

    public init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = MyVerdict(rawValue: raw) ?? .unknown
    }
}

/// How big a dependabot bump is. Mirrors `UpdateType`.
public enum UpdateType: String, Codable, Equatable, CaseIterable {
    case patch
    case minor
    case major
    case unknown

    public init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = UpdateType(rawValue: raw) ?? .unknown
    }
}

/// Which package ecosystem a dependabot bump is in. Mirrors `Ecosystem`.
public enum Ecosystem: String, Codable, Equatable, CaseIterable {
    case npm
    case actions
    case composer
    case other
    case unknown

    public init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = Ecosystem(rawValue: raw) ?? .unknown
    }
}

/// A manual state on one PR. Mirrors `ManualState`.
public enum ManualState: String, Codable, Equatable, CaseIterable {
    case deferred
    case ignored
    case held
    case shownByHand = "shown_by_hand"
    case unknown

    public init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = ManualState(rawValue: raw) ?? .unknown
    }
}

/// Who set a state. Mirrors `SetByKind`.
public enum SetByKind: String, Codable, Equatable, CaseIterable {
    case `operator`
    case perri
    case rule
    case `import`
    case unknown

    public init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = SetByKind(rawValue: raw) ?? .unknown
    }
}

/// What brings a hidden row back. Mirrors `Resurface`.
public enum Resurface: String, Codable, Equatable, CaseIterable {
    case newHead        = "new_head"
    case until
    case rerequested
    case targetVersion  = "target_version"
    case authorActivity = "author_activity"
    case checksGreen    = "checks_green"
    case unknown

    public init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = Resurface(rawValue: raw) ?? .unknown
    }
}

// MARK: - Facts a row carries

/// Who set a state, and the label they gave: the Mac's or device's name for the operator, the focus
/// tag for Perri, empty for a rule and the import. It records who, it does not prove who.
public struct PerriSetBy: Codable, Equatable {
    public let kind: SetByKind
    public let label: String

    public init(kind: SetByKind, label: String = "") {
        self.kind = kind
        self.label = label
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        kind  = (try? c.decode(SetByKind.self, forKey: .kind)) ?? .unknown
        label = (try? c.decode(String.self, forKey: .label)) ?? ""
    }

    enum CodingKeys: String, CodingKey { case kind, label }
}

/// The facts behind a manual state or a rule hold. Mirrors `HiddenFacts`.
public struct PerriHiddenFacts: Codable, Equatable {
    public let state: ManualState
    /// The short note a person or Perri typed; empty for a rule.
    public let reason: String
    public let deferredTo: String?
    public let setBy: PerriSetBy
    /// Absent for a rule hold (the rule holds while it applies).
    public let setAt: Date?
    public let until: Date?
    public let resurfaceOn: [Resurface]

    public init(
        state: ManualState,
        reason: String = "",
        deferredTo: String? = nil,
        setBy: PerriSetBy = PerriSetBy(kind: .unknown),
        setAt: Date? = nil,
        until: Date? = nil,
        resurfaceOn: [Resurface] = []
    ) {
        self.state = state
        self.reason = reason
        self.deferredTo = deferredTo
        self.setBy = setBy
        self.setAt = setAt
        self.until = until
        self.resurfaceOn = resurfaceOn
    }

    enum CodingKeys: String, CodingKey {
        case state, reason, until
        case deferredTo  = "deferred_to"
        case setBy       = "set_by"
        case setAt       = "set_at"
        case resurfaceOn = "resurface_on"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        state       = (try? c.decode(ManualState.self, forKey: .state)) ?? .unknown
        reason      = (try? c.decode(String.self, forKey: .reason)) ?? ""
        deferredTo  = try? c.decode(String.self, forKey: .deferredTo)
        setBy       = (try? c.decode(PerriSetBy.self, forKey: .setBy)) ?? PerriSetBy(kind: .unknown)
        setAt       = PerriWireDate.decode(c, .setAt)
        until       = PerriWireDate.decode(c, .until)
        resurfaceOn = (try? c.decode([Resurface].self, forKey: .resurfaceOn)) ?? []
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(state, forKey: .state)
        try c.encode(reason, forKey: .reason)
        try c.encodeIfPresent(deferredTo, forKey: .deferredTo)
        try c.encode(setBy, forKey: .setBy)
        try c.encodeIfPresent(setAt.map(PerriWireDate.format), forKey: .setAt)
        try c.encodeIfPresent(until.map(PerriWireDate.format), forKey: .until)
        try c.encode(resurfaceOn, forKey: .resurfaceOn)
    }
}

/// What the daemon read about a dependabot PR. `updateType` is absent for a group update or a title it
/// could not read. Mirrors `DependabotFacts`.
public struct PerriDependabotFacts: Codable, Equatable {
    public let updateType: UpdateType?
    public let ecosystem: Ecosystem
    public let fromVersion: String?
    public let toVersion: String?
    public let packageName: String?
    /// Safe to approve in one sweep: the row is in `bumps_ready`.
    public let batchReady: Bool
    public let hasForeignCommits: Bool?

    public init(
        updateType: UpdateType? = nil,
        ecosystem: Ecosystem = .unknown,
        fromVersion: String? = nil,
        toVersion: String? = nil,
        packageName: String? = nil,
        batchReady: Bool = false,
        hasForeignCommits: Bool? = nil
    ) {
        self.updateType = updateType
        self.ecosystem = ecosystem
        self.fromVersion = fromVersion
        self.toVersion = toVersion
        self.packageName = packageName
        self.batchReady = batchReady
        self.hasForeignCommits = hasForeignCommits
    }

    enum CodingKeys: String, CodingKey {
        case ecosystem
        case packageName       = "package"
        case updateType        = "update_type"
        case fromVersion       = "from_version"
        case toVersion         = "to_version"
        case batchReady        = "batch_ready"
        case hasForeignCommits = "has_foreign_commits"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        updateType        = try? c.decode(UpdateType.self, forKey: .updateType)
        ecosystem         = (try? c.decode(Ecosystem.self, forKey: .ecosystem)) ?? .unknown
        fromVersion       = try? c.decode(String.self, forKey: .fromVersion)
        toVersion         = try? c.decode(String.self, forKey: .toVersion)
        packageName       = try? c.decode(String.self, forKey: .packageName)
        batchReady        = (try? c.decode(Bool.self, forKey: .batchReady)) ?? false
        hasForeignCommits = try? c.decode(Bool.self, forKey: .hasForeignCommits)
    }
}

// MARK: - Counts and revision

/// Rows per group. Mirrors `QueueCounts`.
public struct QueueCounts: Decodable, Equatable {
    public let needsYou: Int
    public let bumpsReady: Int
    public let awaitingAuthor: Int
    public let approvedReplies: Int
    public let held: Int
    public let deferred: Int
    public let ignored: Int
    public let ciNotReady: Int

    public init(
        needsYou: Int = 0, bumpsReady: Int = 0, awaitingAuthor: Int = 0, approvedReplies: Int = 0, held: Int = 0,
        deferred: Int = 0, ignored: Int = 0, ciNotReady: Int = 0
    ) {
        self.needsYou = needsYou
        self.bumpsReady = bumpsReady
        self.awaitingAuthor = awaitingAuthor
        self.approvedReplies = approvedReplies
        self.held = held
        self.deferred = deferred
        self.ignored = ignored
        self.ciNotReady = ciNotReady
    }

    enum CodingKeys: String, CodingKey {
        case held, deferred, ignored
        case needsYou       = "needs_you"
        case bumpsReady     = "bumps_ready"
        case awaitingAuthor = "awaiting_author"
        case approvedReplies = "approved_replies"
        case ciNotReady     = "ci_not_ready"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        needsYou       = (try? c.decode(Int.self, forKey: .needsYou)) ?? 0
        bumpsReady     = (try? c.decode(Int.self, forKey: .bumpsReady)) ?? 0
        awaitingAuthor = (try? c.decode(Int.self, forKey: .awaitingAuthor)) ?? 0
        approvedReplies = (try? c.decode(Int.self, forKey: .approvedReplies)) ?? 0
        held           = (try? c.decode(Int.self, forKey: .held)) ?? 0
        deferred       = (try? c.decode(Int.self, forKey: .deferred)) ?? 0
        ignored        = (try? c.decode(Int.self, forKey: .ignored)) ?? 0
        ciNotReady     = (try? c.decode(Int.self, forKey: .ciNotReady)) ?? 0
    }
}

/// "Imported n holds from Perri's notes", for a day after the one-time import.
public struct PerriImportNotice: Decodable, Equatable {
    public let imported: Int
    public let at: Date?

    enum CodingKeys: String, CodingKey { case imported, at }

    public init(imported: Int, at: Date?) {
        self.imported = imported
        self.at = at
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        imported = (try? c.decode(Int.self, forKey: .imported)) ?? 0
        at       = PerriWireDate.decode(c, .at)
    }
}

/// Whether the manual states this Mac applies are the primary's current set. Mirrors `MirrorState`.
/// Absent on the wire means `live`. `stale` is a satellite that lost the primary (or has not heard from
/// it yet): it applies no states, so every row is shown. A word this build does not know decodes to
/// `.unknown`; a client words it as stale (the states may be out of date), never as the raw string.
public enum PerriMirrorState: String, Codable, Equatable, CaseIterable {
    case live
    case stale
    case unknown

    public init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = PerriMirrorState(rawValue: raw) ?? .unknown
    }
}

/// Where a Mac keeps the queue's hidden states. Mirrors `curation.store` (`home | replica | off`). A
/// frame without the field is `home` (a daemon that has no sharing), and a word this build does not
/// know is `home` too: it is only ever read to hide write actions, and a refused write is worded, so
/// the safe reading of an unknown word is the one that still tells the person why.
public enum PerriQueueStore: String, Equatable {
    case home, replica, off
}

/// The queue's counts and a revision that moves only when the curated result does. Mirrors `QueueCuration`.
public struct PerriQueueCuration: Decodable, Equatable {
    public let revision: Int
    public let counts: QueueCounts
    public let importNotice: PerriImportNotice?
    public let mirror: PerriMirrorState
    /// Where this Mac's hidden states live. `off` is a work Mac: it shows the queue and changes nothing.
    public let store: PerriQueueStore

    public init(
        revision: Int, counts: QueueCounts, importNotice: PerriImportNotice? = nil,
        mirror: PerriMirrorState = .live, store: PerriQueueStore = .home
    ) {
        self.revision = revision
        self.counts = counts
        self.importNotice = importNotice
        self.mirror = mirror
        self.store = store
    }

    enum CodingKeys: String, CodingKey {
        case revision, counts, mirror, store
        case importNotice = "import_notice"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        revision     = (try? c.decode(Int.self, forKey: .revision)) ?? 0
        counts       = (try? c.decode(QueueCounts.self, forKey: .counts)) ?? QueueCounts()
        importNotice = try? c.decode(PerriImportNotice.self, forKey: .importNotice)
        mirror       = (try? c.decode(PerriMirrorState.self, forKey: .mirror)) ?? .live
        store        = (try? c.decode(String.self, forKey: .store)).flatMap(PerriQueueStore.init(rawValue:)) ?? .home
    }
}

// MARK: - The frames

/// A `perri_state` frame with the curated queue's parts. `ServerMsg.perriState` keeps its three fields
/// (its callers match on them); this is the whole frame for a surface that shows the groups.
public struct PerriStateFrame: Decodable, Equatable {
    public let tag: String
    /// The rows in Needs you and Bumps ready.
    public let queue: [PrQueueItem]
    /// The rows the queue keeps out of sight, each carrying its `group`.
    public let queueHidden: [PrQueueItem]
    public let curation: PerriQueueCuration?
    /// The queue has not been fetched yet (so an empty `queue` is not "nothing to review").
    public let queueUnfetched: Bool

    enum CodingKeys: String, CodingKey {
        case tag, queue, curation
        case queueHidden    = "queue_hidden"
        case queueUnfetched = "queue_unfetched"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        tag            = try c.decode(String.self, forKey: .tag)
        queue          = try c.decode([PrQueueItem].self, forKey: .queue)
        queueHidden    = (try? c.decode([PrQueueItem].self, forKey: .queueHidden)) ?? []
        curation       = try? c.decode(PerriQueueCuration.self, forKey: .curation)
        queueUnfetched = (try? c.decode(Bool.self, forKey: .queueUnfetched)) ?? false
    }

    /// The frame in `data`, or `nil` when it is not a well-formed `perri_state`.
    public static func decode(from data: Data) -> PerriStateFrame? {
        try? JSONDecoder().decode(PerriStateFrame.self, from: data)
    }
}

/// A `pr_list` pane's content with the queue's counts and revision. `PaneContentWire.prList` keeps its
/// one field (its callers match on it); this is the whole content for a pane that shows the groups.
public struct PrListPayload: Decodable, Equatable {
    public let items: [PrListItemModel]
    public let curation: PerriQueueCuration?

    enum CodingKeys: String, CodingKey { case items, curation }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        items    = try c.decode([PrListItemModel].self, forKey: .items)
        curation = try? c.decode(PerriQueueCuration.self, forKey: .curation)
    }

    /// The `pr_list` content object in `data` (`{"kind":"pr_list","items":[...],"curation":{...}}`).
    public static func decode(from data: Data) -> PrListPayload? {
        try? JSONDecoder().decode(PrListPayload.self, from: data)
    }
}

// MARK: - Acting on a row, and its history

/// The manual-state verbs of `perri_queue_act`. Mirrors `PerriQueueVerb`.
public enum PerriQueueVerb: String, Codable, Equatable, CaseIterable {
    case deferPR = "defer"
    case ignore
    case hold
    case unhide
    case unknown

    public init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = PerriQueueVerb(rawValue: raw) ?? .unknown
    }
}

/// The answer to a `perri_queue_act`: `outcome` is `"ok"` (with the revision and the group the row now
/// sits in) or a closed refusal word (`invalid_args`, `not_found`, `not_permitted`, ...).
public struct PerriQueueActResult: Decodable, Equatable {
    public let requestId: String
    public let outcome: String
    public let revision: Int?
    public let group: QueueGroup?

    public var isOk: Bool { outcome == "ok" }

    enum CodingKeys: String, CodingKey {
        case outcome, revision, group
        case requestId = "request_id"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        requestId = try c.decode(String.self, forKey: .requestId)
        outcome   = (try? c.decode(String.self, forKey: .outcome)) ?? "unknown"
        revision  = try? c.decode(Int.self, forKey: .revision)
        group     = try? c.decode(QueueGroup.self, forKey: .group)
    }
}

/// What happened to a PR's note. Mirrors `AuditEvent`.
public enum PerriAuditEvent: String, Codable, Equatable, CaseIterable {
    case set
    case changed
    case unhidden
    case resurfaced
    case expired
    case retired
    case imported
    case importedSkipped = "imported_skipped"
    case unknown

    public init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = PerriAuditEvent(rawValue: raw) ?? .unknown
    }
}

/// Why a note was cleared or an import line skipped. Mirrors `AuditCause`.
public enum PerriAuditCause: String, Codable, Equatable, CaseIterable {
    case newHead       = "new_head"
    case rerequested
    case mentionedYou  = "mentioned_you"
    case until
    case targetVersion = "target_version"
    case closed
    case merged
    case capacity
    case outOfDate     = "out_of_date"
    case unreadable
    case malformed
    case overLimit     = "over_limit"
    case clockAhead    = "clock_ahead"
    case existing
    case unknown

    public init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = PerriAuditCause(rawValue: raw) ?? .unknown
    }
}

/// One line of a PR's history. Mirrors `AuditEntry`.
public struct PerriQueueHistoryEntry: Decodable, Equatable {
    public let ts: Date?
    public let repo: String
    public let number: Int
    public let event: PerriAuditEvent
    public let state: ManualState?
    public let reason: String?
    public let deferredTo: String?
    public let setBy: PerriSetBy?
    public let headSha: String?
    public let resurfaceOn: [Resurface]
    public let cause: PerriAuditCause?
    /// How many lines a summary entry stands for.
    public let count: Int?

    enum CodingKeys: String, CodingKey {
        case ts, repo, number, event, state, reason, cause, count
        case deferredTo  = "deferred_to"
        case setBy       = "set_by"
        case headSha     = "head_sha"
        case resurfaceOn = "resurface_on"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        ts          = PerriWireDate.decode(c, .ts)
        repo        = (try? c.decode(String.self, forKey: .repo)) ?? ""
        number      = (try? c.decode(Int.self, forKey: .number)) ?? 0
        event       = (try? c.decode(PerriAuditEvent.self, forKey: .event)) ?? .unknown
        state       = try? c.decode(ManualState.self, forKey: .state)
        reason      = try? c.decode(String.self, forKey: .reason)
        deferredTo  = try? c.decode(String.self, forKey: .deferredTo)
        setBy       = try? c.decode(PerriSetBy.self, forKey: .setBy)
        headSha     = try? c.decode(String.self, forKey: .headSha)
        resurfaceOn = (try? c.decode([Resurface].self, forKey: .resurfaceOn)) ?? []
        cause       = try? c.decode(PerriAuditCause.self, forKey: .cause)
        count       = try? c.decode(Int.self, forKey: .count)
    }
}

/// The answer to a `perri_queue_history`: a PR's history, newest first.
public struct PerriQueueHistoryResponse: Decodable, Equatable {
    public let requestId: String
    public let entries: [PerriQueueHistoryEntry]
    public let outcome: String

    enum CodingKeys: String, CodingKey {
        case entries, outcome
        case requestId = "request_id"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        requestId = try c.decode(String.self, forKey: .requestId)
        entries   = (try? c.decode([PerriQueueHistoryEntry].self, forKey: .entries)) ?? []
        outcome   = (try? c.decode(String.self, forKey: .outcome)) ?? "unknown"
    }
}

// MARK: - Dates

/// Decodes the daemon's RFC 3339 instants, with or without fractional seconds.
enum PerriWireDate {
    static func decode<K: CodingKey>(_ c: KeyedDecodingContainer<K>, _ key: K) -> Date? {
        guard let raw = try? c.decode(String.self, forKey: key) else { return nil }
        return parse(raw)
    }

    static func format(_ date: Date) -> String {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime]
        return f.string(from: date)
    }

    static func parse(_ raw: String) -> Date? {
        let plain = ISO8601DateFormatter()
        plain.formatOptions = [.withInternetDateTime]
        if let d = plain.date(from: raw) { return d }
        let fractional = ISO8601DateFormatter()
        fractional.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return fractional.date(from: raw)
    }
}
