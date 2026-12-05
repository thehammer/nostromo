import Foundation

// Wire models for the Stand-up tab. Mirrors `src/data/standup/wire.rs` and the "Wire" section of
// `docs/standup-reports.md`. The daemon has already validated and cleaned everything, so the Mac only
// renders: it never parses report files. Every optional field tolerates absence (the daemon omits
// optional fields, never sends null), an unknown enum string decodes to `.unknown` and is never fatal,
// and one bad list entry drops only that entry.

// MARK: - Link policy

enum StandupLinkPolicy {
    /// A link is opened only if it is `https` and its host is `github.com` or exactly the configured Jira host.
    static func isAllowed(_ url: URL, jiraHost: String?) -> Bool {
        guard url.scheme?.lowercased() == "https", let host = url.host?.lowercased(),
              url.port == nil, url.user == nil, url.password == nil else { return false }
        if host == "github.com" { return true }
        if let jiraHost, !jiraHost.isEmpty { return host == jiraHost.lowercased() }
        return false
    }

    /// The folder the daemon reads (`$HOME/.claude/standup-reports/`; no override exists).
    static var reportsFolder: String {
        NostromoHome.current.appendingPathComponent(".claude/standup-reports", isDirectory: true).path
    }

    /// True when `path` is an absolute path strictly inside `folder`, with no `..` segment.
    static func isInsideReportsFolder(_ path: String, folder: String = reportsFolder) -> Bool {
        guard path.hasPrefix("/"), !path.split(separator: "/").contains("..") else { return false }
        let base = folder.hasSuffix("/") ? String(folder.dropLast()) : folder
        return path.hasPrefix(base + "/") && path.count > base.count + 1
    }

    /// `raw` as a URL when it is `https` at all (the host is checked once the Jira host is known).
    fileprivate static func httpsURL(_ raw: String?) -> URL? {
        guard let raw, let url = URL(string: raw), url.scheme?.lowercased() == "https", url.host != nil else { return nil }
        return url
    }
}

// MARK: - Display and persistence of report text

enum StandupDisplay {
    /// Report text as drawn: invisible, bidi and control characters removed exactly as for other agent text.
    /// Line breaks are kept. Display only: the model's strings are never changed.
    static func clean(_ text: String) -> String {
        guard !text.isEmpty else { return text }
        return text.split(separator: "\n", omittingEmptySubsequences: false)
            .map { AgentDisplayText.plain(String($0), limit: 20_000) ?? "" }
            .joined(separator: "\n")
    }

    /// A section or row key as written to UserDefaults: a `t:<title>` segment is replaced by a stable hash,
    /// so no report text is persisted. Keyed segments and item ids stay as they are.
    static func storedKey(_ key: String) -> String {
        guard key.contains("t:") else { return key }
        return key.split(separator: "/", omittingEmptySubsequences: false).map { segment -> String in
            guard segment.hasPrefix("t:") else { return String(segment) }
            var hash: UInt64 = 0xcbf29ce484222325
            for byte in segment.utf8 { hash = (hash ^ UInt64(byte)) &* 0x100000001b3 }
            return "t#" + String(hash, radix: 16)
        }.joined(separator: "/")
    }
}

// MARK: - Lossy decoding helpers

/// Decodes one element, or nothing when that element is malformed (so a list drops only the bad entry).
private struct Lossy<T: Decodable>: Decodable {
    let value: T?
    init(from decoder: Decoder) throws { value = try? T(from: decoder) }
}

private extension KeyedDecodingContainer {
    func lossyList<T: Decodable>(_ type: T.Type, forKey key: Key) -> [T] {
        guard let list = try? decodeIfPresent([Lossy<T>].self, forKey: key) else { return [] }
        return list.compactMap(\.value)
    }

    func string(_ key: Key) -> String? { try? decodeIfPresent(String.self, forKey: key) }
}

/// Accepts any JSON value: used to check that a field is an array without decoding the elements.
private struct StandupJSONSkip: Decodable { init(from decoder: Decoder) throws {} }

/// An enum decoded from a string; anything unknown becomes `.unknown`.
private protocol StandupWireEnum: RawRepresentable where RawValue == String {
    static var unknownCase: Self { get }
}

private extension StandupWireEnum {
    static func lenient(_ decoder: Decoder) -> Self {
        let raw = try? decoder.singleValueContainer().decode(String.self)
        return raw.flatMap(Self.init(rawValue:)) ?? unknownCase
    }
}

// MARK: - Enums

enum StandupFolder: String, Decodable, StandupWireEnum {
    case loading, ready, notSetUp = "not_set_up", error, unknown
    static var unknownCase: StandupFolder { .unknown }
    init(from decoder: Decoder) throws { self = Self.lenient(decoder) }
}

enum StandupTodayKind: String, Decodable, StandupWireEnum {
    case ok, failed, skipped, unreadable, none, unknown
    static var unknownCase: StandupTodayKind { .unknown }
    init(from decoder: Decoder) throws { self = Self.lenient(decoder) }
}

enum StandupDerived: String, Decodable, StandupWireEnum {
    case unknown, noMeeting = "no_meeting", cancelled, declined, upcoming, missed
    static var unknownCase: StandupDerived { .unknown }
    init(from decoder: Decoder) throws { self = Self.lenient(decoder) }
}

enum StandupOutcome: String, Decodable, StandupWireEnum {
    case ok, failed, skipped, malformed
    case tooLarge = "too_large", newerVersion = "newer_version", markdownOnly = "markdown_only", unknown
    static var unknownCase: StandupOutcome { .unknown }
    init(from decoder: Decoder) throws { self = Self.lenient(decoder) }
}

enum StandupStatus: String, Decodable, StandupWireEnum {
    case ok, skipped, failed, unknown
    static var unknownCase: StandupStatus { .unknown }
    init(from decoder: Decoder) throws { self = Self.lenient(decoder) }
}

enum StandupFlag: String, Decodable, StandupWireEnum, Hashable {
    case needsTicket = "needs_ticket"
    case changesRequested = "changes_requested"
    case multiPrSeries = "multi_pr_series"
    case securitySensitive = "security_sensitive"
    case phiSensitiveChange = "phi_sensitive_change"
    case touchesMyTicket = "touches_my_ticket"
    case unknown
    static var unknownCase: StandupFlag { .unknown }
    init(from decoder: Decoder) throws { self = Self.lenient(decoder) }

    /// The words shown for the flag; nil for one this version does not know.
    var words: String? {
        switch self {
        case .needsTicket:        return "Needs a ticket"
        case .changesRequested:   return "Changes requested"
        case .multiPrSeries:      return "Series"
        case .securitySensitive:  return "Security"
        case .phiSensitiveChange: return "PHI-sensitive change"
        case .touchesMyTicket:    return "Your ticket"
        case .unknown:            return nil
        }
    }
}

enum StandupLabel: String, Decodable, StandupWireEnum {
    case cause, fix, evidence, next, decision, question, note, unknown
    static var unknownCase: StandupLabel { .unknown }
    init(from decoder: Decoder) throws { self = Self.lenient(decoder) }

    /// The bold prefix ("Cause:"); nil renders the text plain.
    var prefix: String? {
        switch self {
        case .unknown: return nil
        default:       return rawValue.prefix(1).uppercased() + rawValue.dropFirst() + ":"
        }
    }
}

// MARK: - State

struct StandupTodayState: Decodable, Equatable {
    var kind: StandupTodayKind = .unknown
    var count: Int?
    var derived: StandupDerived?
    var meetingStartLine: String?

    init() {}

    enum CodingKeys: String, CodingKey { case kind, count, derived, meetingStartLine = "meeting_start_line" }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        kind = (try? c.decodeIfPresent(StandupTodayKind.self, forKey: .kind)) ?? .unknown
        count = try? c.decodeIfPresent(Int.self, forKey: .count)
        derived = try? c.decodeIfPresent(StandupDerived.self, forKey: .derived)
        meetingStartLine = c.string(.meetingStartLine)
    }
}

struct StandupDayEntry: Decodable, Equatable {
    var date: String
    var outcome: StandupOutcome = .unknown
    var itemCount: Int?
    var hasJson = false
    var hasMd = false

    enum CodingKeys: String, CodingKey {
        case date, outcome, itemCount = "item_count", hasJson = "has_json", hasMd = "has_md"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        date = try c.decode(String.self, forKey: .date)
        outcome = (try? c.decodeIfPresent(StandupOutcome.self, forKey: .outcome)) ?? .unknown
        itemCount = try? c.decodeIfPresent(Int.self, forKey: .itemCount)
        hasJson = (try? c.decodeIfPresent(Bool.self, forKey: .hasJson)) ?? false
        hasMd = (try? c.decodeIfPresent(Bool.self, forKey: .hasMd)) ?? false
    }
}

struct StandupState: Decodable, Equatable {
    var folder: StandupFolder = .unknown
    var errorClass: String?
    var today = ""
    var todayState = StandupTodayState()
    var days: [StandupDayEntry] = []
    var latest: StandupDay?
    var lastGood: String?
    var jiraHost: String?

    init() {}

    enum CodingKeys: String, CodingKey {
        case folder, today, days, latest
        case errorClass = "error_class", todayState = "today_state", lastGood = "last_good", jiraHost = "jira_host"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        // Not recognisably a state (a required field missing or of the wrong type): throw, so the frame is ignored.
        _ = try c.decode(String.self, forKey: .folder)
        today = try c.decode(String.self, forKey: .today)
        if c.contains(.days) { _ = try c.decode([StandupJSONSkip].self, forKey: .days) }
        folder = (try? c.decodeIfPresent(StandupFolder.self, forKey: .folder)) ?? .unknown
        errorClass = c.string(.errorClass)
        todayState = (try? c.decodeIfPresent(StandupTodayState.self, forKey: .todayState)) ?? StandupTodayState()
        days = c.lossyList(StandupDayEntry.self, forKey: .days)
        jiraHost = c.string(.jiraHost)
        lastGood = c.string(.lastGood)
        latest = (try? c.decodeIfPresent(StandupDay.self, forKey: .latest))?.restrictingLinks(toJiraHost: jiraHost)
    }
}

// MARK: - Day

struct StandupDay: Decodable, Equatable {
    var date: String
    var outcome: StandupOutcome = .unknown
    var malformedCode: String?
    var hasMd = false
    var mdPath: String?
    var digest = ""
    var report: StandupReport?

    enum CodingKeys: String, CodingKey {
        case date, outcome, digest, report
        case malformedCode = "malformed_code", hasMd = "has_md", mdPath = "md_path"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        date = try c.decode(String.self, forKey: .date)
        outcome = (try? c.decodeIfPresent(StandupOutcome.self, forKey: .outcome)) ?? .unknown
        malformedCode = c.string(.malformedCode)
        hasMd = (try? c.decodeIfPresent(Bool.self, forKey: .hasMd)) ?? false
        mdPath = c.string(.mdPath)
        digest = c.string(.digest) ?? ""
        report = try? c.decodeIfPresent(StandupReport.self, forKey: .report)
    }

    /// This day with every link that fails the allowlist removed (https; github.com or the Jira host).
    func restrictingLinks(toJiraHost host: String?) -> StandupDay {
        var day = self
        day.report?.sections = report?.sections.map { $0.restrictingLinks(toJiraHost: host) } ?? []
        return day
    }
}

struct StandupWarning: Decodable, Equatable {
    var source = ""
    var code = ""
    var text = ""

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        source = c.string(.source) ?? ""
        code = c.string(.code) ?? ""
        text = c.string(.text) ?? ""
    }
    enum CodingKeys: String, CodingKey { case source, code, text }
}

struct StandupReport: Decodable, Equatable {
    var status: StandupStatus = .unknown
    var reason: String?
    var reasonText: String?
    var generatedLine = ""
    var late = false
    var windowLine: String?
    var dateLine = ""
    var warnings: [StandupWarning] = []
    var sections: [StandupSection] = []

    enum CodingKeys: String, CodingKey {
        case status, reason, late, warnings, sections
        case reasonText = "reason_text", generatedLine = "generated_line", windowLine = "window_line", dateLine = "date_line"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        status = (try? c.decodeIfPresent(StandupStatus.self, forKey: .status)) ?? .unknown
        reason = c.string(.reason)
        reasonText = c.string(.reasonText)
        generatedLine = c.string(.generatedLine) ?? ""
        late = (try? c.decodeIfPresent(Bool.self, forKey: .late)) ?? false
        windowLine = c.string(.windowLine)
        dateLine = c.string(.dateLine) ?? ""
        warnings = c.lossyList(StandupWarning.self, forKey: .warnings)
        sections = c.lossyList(StandupSection.self, forKey: .sections)
    }
}

// MARK: - Sections and items

struct StandupSection: Decodable, Equatable {
    /// The key path from the root, unique across the report.
    var path: String
    var level = 1
    var title = ""
    var summary: String?
    var flags: [StandupFlag] = []
    /// Every item below this section.
    var count = 0
    var sections: [StandupSection] = []
    var items: [StandupItem] = []

    enum CodingKeys: String, CodingKey { case path, level, title, summary, flags, count, sections, items }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        path = try c.decode(String.self, forKey: .path)
        level = (try? c.decodeIfPresent(Int.self, forKey: .level)) ?? 1
        title = c.string(.title) ?? ""
        summary = c.string(.summary)
        flags = c.lossyList(StandupFlag.self, forKey: .flags)
        count = (try? c.decodeIfPresent(Int.self, forKey: .count)) ?? 0
        sections = c.lossyList(StandupSection.self, forKey: .sections)
        items = c.lossyList(StandupItem.self, forKey: .items)
    }

    func restrictingLinks(toJiraHost host: String?) -> StandupSection {
        var copy = self
        copy.sections = sections.map { $0.restrictingLinks(toJiraHost: host) }
        copy.items = items.map { $0.restrictingLinks(toJiraHost: host) }
        return copy
    }
}

struct StandupLink: Equatable {
    var label: String
    var url: URL
}

struct StandupPR: Decodable, Equatable {
    var repo: String
    /// Unbounded on the wire (u64), never an `Int`.
    var number: UInt64
    var label: String
    var url: URL?

    enum CodingKeys: String, CodingKey { case repo, number, label, url }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        repo = try c.decode(String.self, forKey: .repo)
        number = try c.decode(UInt64.self, forKey: .number)
        label = c.string(.label) ?? "\(repo.split(separator: "/").last.map(String.init) ?? repo)#\(number)"
        url = StandupLinkPolicy.httpsURL(c.string(.url))
    }
}

struct StandupRelated: Decodable, Equatable {
    var key: String
    var url: URL?

    enum CodingKeys: String, CodingKey { case key, url }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        key = try c.decode(String.self, forKey: .key)
        url = StandupLinkPolicy.httpsURL(c.string(.url))
    }
}

struct StandupItem: Decodable, Equatable {
    var id: String
    var headline = ""
    var flags: [StandupFlag] = []
    var ticket: String?
    var ticketURL: URL?
    var status: String?
    var ticketLine: String?
    var related: [StandupRelated] = []
    var prs: [StandupPR] = []
    var details: [StandupNode] = []

    enum CodingKeys: String, CodingKey {
        case id, headline, flags, ticket, status, related, prs, details
        case ticketURL = "ticket_url", ticketLine = "ticket_line"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        headline = c.string(.headline) ?? ""
        flags = c.lossyList(StandupFlag.self, forKey: .flags)
        ticket = c.string(.ticket)
        ticketURL = StandupLinkPolicy.httpsURL(c.string(.ticketURL))
        status = c.string(.status)
        ticketLine = c.string(.ticketLine)
        related = c.lossyList(StandupRelated.self, forKey: .related)
        prs = c.lossyList(StandupPR.self, forKey: .prs)
        details = c.lossyList(StandupNode.self, forKey: .details)
    }

    func restrictingLinks(toJiraHost host: String?) -> StandupItem {
        var copy = self
        if let url = ticketURL, !StandupLinkPolicy.isAllowed(url, jiraHost: host) { copy.ticketURL = nil }
        copy.related = related.map { r in
            var r = r
            if let url = r.url, !StandupLinkPolicy.isAllowed(url, jiraHost: host) { r.url = nil }
            return r
        }
        copy.prs = prs.map { p in
            var p = p
            if let url = p.url, !StandupLinkPolicy.isAllowed(url, jiraHost: host) { p.url = nil }
            return p
        }
        return copy
    }

    /// The headline's flag words, in wire order.
    var flagWords: [String] { flags.compactMap(\.words) }
}

/// One detail line: optional label, text, and nested lines. A bare string on the wire is a node with no label.
struct StandupNode: Decodable, Equatable {
    var label: StandupLabel?
    var text = ""
    var children: [StandupNode] = []

    enum CodingKeys: String, CodingKey { case label, text, children }

    init(label: StandupLabel? = nil, text: String, children: [StandupNode] = []) {
        self.label = label; self.text = text; self.children = children
    }

    init(from decoder: Decoder) throws {
        if let plain = try? decoder.singleValueContainer().decode(String.self) {
            text = plain
            return
        }
        let c = try decoder.container(keyedBy: CodingKeys.self)
        label = (try? c.decodeIfPresent(StandupLabel.self, forKey: .label)).flatMap { $0 == .unknown ? nil : $0 }
        text = try c.decode(String.self, forKey: .text)
        children = c.lossyList(StandupNode.self, forKey: .children)
    }
}

// MARK: - Client frame replies

/// `standup_day {request_id, result}`: `result` is `{status: "ok", value: StandupDay}` or `{status: "err", ...}`.
struct StandupDayReply: Decodable {
    let requestId: String
    let day: StandupDay?
    let errorCode: String?

    enum CodingKeys: String, CodingKey { case requestId = "request_id", result }
    enum ResultKeys: String, CodingKey { case status, value }
    enum ErrorKeys: String, CodingKey { case code }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        requestId = try c.decode(String.self, forKey: .requestId)
        // A reply that is not recognisably a day result still ends the request, as a plain failure.
        guard let r = try? c.nestedContainer(keyedBy: ResultKeys.self, forKey: .result) else {
            day = nil
            errorCode = "undecodable"
            return
        }
        if (try? r.decode(String.self, forKey: .status)) == "ok" {
            day = try? r.decode(StandupDay.self, forKey: .value)
            errorCode = day == nil ? "undecodable" : nil
        } else {
            day = nil
            errorCode = (try? r.nestedContainer(keyedBy: ErrorKeys.self, forKey: .value))
                .flatMap { try? $0.decode(String.self, forKey: .code) } ?? "error"
        }
    }
}

/// The `standup_state` frame wrapper.
struct StandupStateFrame: Decodable {
    let state: StandupState
}

/// The `standup_day_request` client frame.
struct StandupDayRequestFrame: Encodable {
    let type = "standup_day_request"
    let requestId: String
    let date: String
    enum CodingKeys: String, CodingKey { case type, requestId = "request_id", date }
}
