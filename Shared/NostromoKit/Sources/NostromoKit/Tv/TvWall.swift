// NostromoKit — TvWall.swift
//
// The Apple TV summary wall's wire and brain (docs/device-tv.md T5/T6). Pure: no clock of its own, no disk.
//
//   Wire models   `TvWallReply` and what it holds (goldens: tests/fixtures/tv/wall-*.json). Decoding is lenient:
//                 unknown fields are ignored and an unknown word never throws and never turns red.
//   TvWallModel   what the last successful answer says, and the TV's own judgement of it at a given `now`:
//                 the pill and sentence, staleness (30 s, 2 min), offline satellites, stable tile order,
//                 "+N more", the Mother line, and when the wall dims. `screen(at:)` is everything a view draws.
//   TvWallDrift   the burn-in shift, a pure function of time.
//
// Nothing here is written anywhere: the model lives in memory and is rebuilt by the next answer.

import Foundation

// MARK: - Wire

public enum TvSummaryState: String, Equatable, Sendable {
    case red, amber, green
}

public struct TvWallSummary: Decodable, Equatable, Sendable {
    public let state: TvSummaryState
    public let now: Int
    public let waiting: Int

    private enum CodingKeys: String, CodingKey { case state, now, waiting }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        now = try c.decodeIfPresent(Int.self, forKey: .now) ?? 0
        waiting = try c.decodeIfPresent(Int.self, forKey: .waiting) ?? 0
        // An unknown word is read from the counts, never guessed as green over a red count.
        let word = try? c.decodeIfPresent(String.self, forKey: .state)
        state = word.flatMap(TvSummaryState.init(rawValue:)) ?? (now > 0 ? .red : waiting > 0 ? .amber : .green)
    }
}

public enum TvHostLevel: String, Decodable, Equatable, Sendable {
    case counts, names, details

    public init(from decoder: Decoder) throws {
        let word = try? decoder.singleValueContainer().decode(String.self)
        self = word.flatMap(Self.init(rawValue:)) ?? .counts
    }
}

public enum TvDot: String, Decodable, Equatable, Sendable {
    case red, amber, green, grey

    public init(from decoder: Decoder) throws {
        let word = try? decoder.singleValueContainer().decode(String.self)
        self = word.flatMap(Self.init(rawValue:)) ?? .grey
    }
}

public struct TvHostCounts: Decodable, Equatable, Sendable {
    public let blocked: Int
    public let problem: Int
    public let waiting: Int
    public let working: Int
    public let idle: Int

    private enum CodingKeys: String, CodingKey { case blocked, problem, waiting, working, idle }

    init() { blocked = 0; problem = 0; waiting = 0; working = 0; idle = 0 }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        blocked = try c.decodeIfPresent(Int.self, forKey: .blocked) ?? 0
        problem = try c.decodeIfPresent(Int.self, forKey: .problem) ?? 0
        waiting = try c.decodeIfPresent(Int.self, forKey: .waiting) ?? 0
        working = try c.decodeIfPresent(Int.self, forKey: .working) ?? 0
        idle = try c.decodeIfPresent(Int.self, forKey: .idle) ?? 0
    }

    /// Sessions that are not idle.
    var active: Int { blocked + problem + waiting + working }
}

public enum TvTileSection: String, Decodable, Equatable, Sendable {
    case now, waiting, working

    public init(from decoder: Decoder) throws {
        let word = try? decoder.singleValueContainer().decode(String.self)
        self = word.flatMap(Self.init(rawValue:)) ?? .working
    }
}

public enum TvTileState: String, Decodable, Equatable, Sendable {
    case blocked, problem, waiting, working

    /// An unknown word reads as working: quiet, never red.
    public init(from decoder: Decoder) throws {
        let word = try? decoder.singleValueContainer().decode(String.self)
        self = word.flatMap(Self.init(rawValue:)) ?? .working
    }
}

public struct TvWallTile: Decodable, Equatable, Sendable {
    public let id: String
    public let section: TvTileSection
    public let state: TvTileState
    public let problem: String?
    public let sinceMs: Int64?
    public let name: String
    public let label: String?
    public let summary: String?

    private enum CodingKeys: String, CodingKey {
        case id, section, state, problem, sinceMs = "since_ms", name, label, summary
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        section = try c.decodeIfPresent(TvTileSection.self, forKey: .section) ?? .working
        state = try c.decodeIfPresent(TvTileState.self, forKey: .state) ?? .working
        problem = try c.decodeIfPresent(String.self, forKey: .problem)
        sinceMs = try c.decodeIfPresent(Int64.self, forKey: .sinceMs)
        name = try c.decode(String.self, forKey: .name)
        label = try c.decodeIfPresent(String.self, forKey: .label)
        summary = try c.decodeIfPresent(String.self, forKey: .summary)
    }
}

public struct TvWallHost: Decodable, Equatable, Sendable {
    public let host: String
    public let level: TvHostLevel
    public let primary: Bool
    public let online: Bool
    public let offlineSinceMs: Int64?
    public let dot: TvDot
    public let counts: TvHostCounts
    public let tiles: [TvWallTile]
    public let more: Int

    private enum CodingKeys: String, CodingKey {
        case host, level, primary, online, offlineSinceMs = "offline_since_ms", dot, counts, tiles, more
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        host = try c.decode(String.self, forKey: .host)
        level = try c.decodeIfPresent(TvHostLevel.self, forKey: .level) ?? .counts
        primary = try c.decodeIfPresent(Bool.self, forKey: .primary) ?? false
        online = try c.decodeIfPresent(Bool.self, forKey: .online) ?? true
        offlineSinceMs = try c.decodeIfPresent(Int64.self, forKey: .offlineSinceMs)
        dot = try c.decodeIfPresent(TvDot.self, forKey: .dot) ?? .grey
        counts = try c.decodeIfPresent(TvHostCounts.self, forKey: .counts) ?? TvHostCounts()
        tiles = try c.decodeIfPresent([TvWallTile].self, forKey: .tiles) ?? []
        more = try c.decodeIfPresent(Int.self, forKey: .more) ?? 0
    }
}

public enum TvMotherJobState: String, Decodable, Equatable, Sendable {
    case running, awaiting, failed

    public init(from decoder: Decoder) throws {
        let word = try? decoder.singleValueContainer().decode(String.self)
        self = word.flatMap(Self.init(rawValue:)) ?? .running
    }
}

public struct TvMotherJob: Decodable, Equatable, Sendable {
    public let id: String
    public let host: String
    public let state: TvMotherJobState
    public let name: String?
    public let statusLine: String?

    private enum CodingKeys: String, CodingKey { case id, host, state, name, statusLine = "status_line" }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        host = try c.decodeIfPresent(String.self, forKey: .host) ?? ""
        state = try c.decodeIfPresent(TvMotherJobState.self, forKey: .state) ?? .running
        name = try c.decodeIfPresent(String.self, forKey: .name)
        statusLine = try c.decodeIfPresent(String.self, forKey: .statusLine)
    }
}

public struct TvWallMother: Decodable, Equatable, Sendable {
    public let running: Int
    public let awaiting: Int
    public let failed: Int
    public let jobs: [TvMotherJob]

    private enum CodingKeys: String, CodingKey { case running, awaiting, failed, jobs }

    init() { running = 0; awaiting = 0; failed = 0; jobs = [] }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        running = try c.decodeIfPresent(Int.self, forKey: .running) ?? 0
        awaiting = try c.decodeIfPresent(Int.self, forKey: .awaiting) ?? 0
        failed = try c.decodeIfPresent(Int.self, forKey: .failed) ?? 0
        jobs = try c.decodeIfPresent([TvMotherJob].self, forKey: .jobs) ?? []
    }
}

public struct TvWallAnswer: Decodable, Equatable, Sendable {
    public let rev: String
    public let asOfMs: Int64
    public let privacy: Bool
    public let summary: TvWallSummary
    public let hosts: [TvWallHost]
    public let mother: TvWallMother

    private enum CodingKeys: String, CodingKey { case rev, asOfMs = "as_of_ms", privacy, summary, hosts, mother }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        rev = try c.decode(String.self, forKey: .rev)
        asOfMs = try c.decodeIfPresent(Int64.self, forKey: .asOfMs) ?? 0
        privacy = try c.decodeIfPresent(Bool.self, forKey: .privacy) ?? false
        summary = try c.decode(TvWallSummary.self, forKey: .summary)
        hosts = try c.decodeIfPresent([TvWallHost].self, forKey: .hosts) ?? []
        mother = try c.decodeIfPresent(TvWallMother.self, forKey: .mother) ?? TvWallMother()
    }
}

/// `POST /v1/tv/wall` answers a whole wall, or "unchanged" when `after` was the current rev.
public enum TvWallReply: Decodable, Equatable, Sendable {
    case wall(TvWallAnswer)
    case unchanged(rev: String, asOfMs: Int64)

    private enum CodingKeys: String, CodingKey { case unchanged, rev, asOfMs = "as_of_ms" }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        if try c.decodeIfPresent(Bool.self, forKey: .unchanged) == true {
            self = .unchanged(rev: try c.decode(String.self, forKey: .rev),
                              asOfMs: try c.decodeIfPresent(Int64.self, forKey: .asOfMs) ?? 0)
        } else {
            self = .wall(try TvWallAnswer(from: decoder))
        }
    }
}

// MARK: - What the screen draws

/// How the TV judges the last answer, from its own clock.
public enum TvStaleness: Equatable, Sendable {
    /// No answer yet.
    case connecting
    /// Under 30 s.
    case fresh
    /// 30 s up to 2 min: the "Updated" time turns amber-grey.
    case aging
    /// 2 min or more: grey everywhere.
    case lost
}

/// A colour's meaning. Grey is the TV's own: the primary never sends it for the wall as a whole.
public enum TvTone: Equatable, Sendable {
    case red, amber, green, blue, grey
}

public struct TvSummaryView: Equatable, Sendable {
    public let tone: TvTone
    public let sentence: String
    public let secondary: String?
}

public struct TvUpdatedView: Equatable, Sendable {
    public let text: String
    public let isStale: Bool
}

public struct TvTileView: Equatable, Identifiable, Sendable {
    public let id: String
    public let name: String
    public let stateWord: String
    public let duration: String?
    public let tone: TvTone
}

public struct TvSectionView: Equatable, Sendable {
    public let title: String
    public let tiles: [TvTileView]
}

public struct TvHostLayout: Equatable, Sendable {
    public let sections: [TvSectionView]
    public let moreLabel: String?
}

public struct TvHostView: Equatable, Identifiable, Sendable {
    public let id: String
    public let name: String
    public let dot: TvTone
    public let connection: String
    public let isOffline: Bool
    public let sections: [TvSectionView]
    public let countsLine: String?
    public let idleLine: String?
    public let unnamedLine: String?
    public let more: Int

    /// What fits in `capacity` rows. When there is more than fits, the "+N more" label takes one of the rows;
    /// N includes the answer's own `more`.
    public func fitted(capacity: Int) -> TvHostLayout {
        let total = sections.reduce(more) { $0 + $1.tiles.count }
        guard total > capacity else { return TvHostLayout(sections: sections, moreLabel: nil) }
        let shown = max(capacity - 1, 0)
        var room = shown
        var kept: [TvSectionView] = []
        for section in sections where room > 0 {
            let tiles = Array(section.tiles.prefix(room))
            room -= tiles.count
            if !tiles.isEmpty { kept.append(TvSectionView(title: section.title, tiles: tiles)) }
        }
        return TvHostLayout(sections: kept, moreLabel: "+\(total - shown) more")
    }
}

public struct TvMotherJobView: Equatable, Identifiable, Sendable {
    public let id: String
    public let host: String
    public let name: String?
    public let statusLine: String?
}

public struct TvMotherView: Equatable, Sendable {
    public let summary: String
    public let tone: TvTone
    public let jobs: [TvMotherJobView]
}

public struct TvWallScreen: Equatable, Sendable {
    public let staleness: TvStaleness
    public let summary: TvSummaryView
    public let updated: TvUpdatedView?
    public let offlineChips: [String]
    public let hosts: [TvHostView]
    public let mother: TvMotherView?
    public let isDimmed: Bool
    public let dimmedText: String?
}

// MARK: - The model

public struct TvWallModel: Equatable, Sendable {
    public static let agingAfter: TimeInterval = 30
    public static let lostAfter: TimeInterval = 120
    public static let dimAfter: TimeInterval = 30 * 60

    /// When the TV last got an answer (a wall or "unchanged"), by the TV's clock.
    public private(set) var lastAnswerAt: Date?

    private let primaryName: String
    private let timeZone: TimeZone
    private let locale: Locale
    private var answer: TvWallAnswer?
    private var asOfMs: Int64 = 0
    /// Tile ids per host and section, in the order the screen draws them.
    private var order: [String: [String]] = [:]
    /// When the current run of green answers began.
    private var calmSince: Date?
    /// When a change last brought a dimmed (or lost) wall back.
    private var wokeAt: Date?

    public init(primaryName: String, timeZone: TimeZone = .current, locale: Locale = .current) {
        self.primaryName = primaryName
        self.timeZone = timeZone
        self.locale = locale
    }

    public mutating func apply(_ reply: TvWallReply, receivedAt: Date) {
        switch reply {
        case .unchanged(_, let asOf):
            guard answer != nil else { return }
            lastAnswerAt = receivedAt
            asOfMs = asOf
        case .wall(let new):
            let wasQuiet = isDimmed(at: receivedAt) || staleness(at: receivedAt) == .lost
            if wasQuiet, new.rev != answer?.rev { wokeAt = receivedAt }
            order = Self.merged(order, with: new)
            if new.summary.state == .green { calmSince = calmSince ?? receivedAt } else { calmSince = nil }
            answer = new
            asOfMs = new.asOfMs
            lastAnswerAt = receivedAt
        }
    }

    /// Forgets the wall (a `401`): nothing of it is kept.
    public mutating func clear() {
        lastAnswerAt = nil
        answer = nil
        asOfMs = 0
        order = [:]
        calmSince = nil
        wokeAt = nil
    }

    public func staleness(at now: Date) -> TvStaleness {
        guard let lastAnswerAt else { return .connecting }
        let elapsed = max(0, now.timeIntervalSince(lastAnswerAt))
        if elapsed >= Self.lostAfter { return .lost }
        if elapsed >= Self.agingAfter { return .aging }
        return .fresh
    }

    public func screen(at now: Date) -> TvWallScreen {
        let state = staleness(at: now)
        guard let answer, let lastAnswerAt, state != .connecting else {
            return TvWallScreen(
                staleness: .connecting,
                summary: TvSummaryView(tone: .grey, sentence: "Connecting to \(primaryName)\u{2026}", secondary: nil),
                updated: nil, offlineChips: [], hosts: [], mother: nil, isDimmed: false, dimmedText: nil)
        }
        let lost = state == .lost
        let hosts = answer.hosts.map { hostView($0, lost: lost) }
        let dimmed = isDimmed(at: now)
        return TvWallScreen(
            staleness: state,
            summary: summaryView(answer.summary, lost: lost, lastAnswerAt: lastAnswerAt),
            updated: TvUpdatedView(text: "Updated \(time(lastAnswerAt))", isStale: state != .fresh),
            offlineChips: answer.hosts.filter { !$0.online }.map { offlineChip($0) },
            hosts: hosts,
            mother: motherView(answer.mother, lost: lost),
            isDimmed: dimmed,
            dimmedText: dimmed ? "All clear \u{00B7} \(time(lastAnswerAt))" : nil)
    }

    // MARK: Dimming

    /// Green for 30 minutes, with no change since the run began or the last wake. Never while lost.
    func isDimmed(at now: Date) -> Bool {
        guard let answer, answer.summary.state == .green, let calmSince else { return false }
        switch staleness(at: now) {
        case .fresh, .aging: break
        case .connecting, .lost: return false
        }
        return now.timeIntervalSince(max(calmSince, wokeAt ?? .distantPast)) >= Self.dimAfter
    }

    // MARK: Order

    /// Survivors keep their place; a tile new to a section (new, or moved there) goes after them, in wire order.
    private static func merged(_ old: [String: [String]], with answer: TvWallAnswer) -> [String: [String]] {
        var merged: [String: [String]] = [:]
        for host in answer.hosts {
            for section in TvTileSection.drawOrder {
                let key = orderKey(host: host.host, section: section)
                let wireIds = host.tiles.filter { $0.section == section }.map(\.id)
                let wire = Set(wireIds)
                let survivors = (old[key] ?? []).filter(wire.contains)
                var seen = Set(survivors)
                let arrivals = wireIds.filter { seen.insert($0).inserted }
                merged[key] = survivors + arrivals
            }
        }
        return merged
    }

    private static func orderKey(host: String, section: TvTileSection) -> String { "\(host)\u{0}\(section.rawValue)" }

    // MARK: Views

    private func summaryView(_ summary: TvWallSummary, lost: Bool, lastAnswerAt: Date) -> TvSummaryView {
        if lost {
            return TvSummaryView(tone: .grey, sentence: "Not connected since \(time(lastAnswerAt))", secondary: nil)
        }
        switch summary.state {
        case .red:
            let sentence = summary.now > 0 ? (summary.now == 1 ? "1 needs you now" : "\(summary.now) need you now")
                                           : "Needs you now"
            return TvSummaryView(tone: .red, sentence: sentence,
                                 secondary: summary.waiting > 0 ? "\(summary.waiting) waiting on you" : nil)
        case .amber:
            return TvSummaryView(tone: .amber,
                                 sentence: summary.waiting > 0 ? "\(summary.waiting) waiting on you" : "Waiting on you",
                                 secondary: nil)
        case .green:
            return TvSummaryView(tone: .green, sentence: "All clear", secondary: nil)
        }
    }

    private func hostView(_ host: TvWallHost, lost: Bool) -> TvHostView {
        guard host.online else {
            return TvHostView(
                id: host.host, name: host.host, dot: .grey,
                connection: host.offlineSinceMs.map { "offline since \(time(Self.date(ms: $0)))" } ?? "offline",
                isOffline: true, sections: [], countsLine: nil, idleLine: nil, unnamedLine: nil, more: 0)
        }
        let sections = sectionViews(host, lost: lost)
        let named = sections.reduce(0) { $0 + $1.tiles.count }
        let unnamed = host.counts.active - named - host.more
        return TvHostView(
            id: host.host, name: host.host, dot: tone(for: host.dot, lost: lost), connection: "Connected",
            isOffline: false, sections: sections,
            countsLine: named == 0 ? Self.countsLine(host.counts) : nil,
            idleLine: host.counts.idle > 0 ? "\(host.counts.idle) idle" : nil,
            unnamedLine: named > 0 && unnamed > 0 ? "\(unnamed) not named" : nil,
            more: host.more)
    }

    private func sectionViews(_ host: TvWallHost, lost: Bool) -> [TvSectionView] {
        var byId: [String: TvWallTile] = [:]
        for tile in host.tiles where byId[tile.id] == nil { byId[tile.id] = tile }
        return TvTileSection.drawOrder.compactMap { section -> TvSectionView? in
            let ids = order[Self.orderKey(host: host.host, section: section)] ?? []
            let tiles = ids.compactMap { byId[$0] }.map { tileView($0, lost: lost) }
            return tiles.isEmpty ? nil : TvSectionView(title: section.title, tiles: tiles)
        }
    }

    private func tileView(_ tile: TvWallTile, lost: Bool) -> TvTileView {
        let tone: TvTone
        switch tile.state {
        case .blocked, .problem: tone = .red
        case .waiting: tone = .amber
        case .working: tone = .blue
        }
        return TvTileView(id: tile.id, name: tile.name, stateWord: tile.state.word,
                          duration: tile.sinceMs.map { Self.duration(seconds: (asOfMs - $0) / 1000) },
                          tone: lost ? .grey : tone)
    }

    private func motherView(_ mother: TvWallMother, lost: Bool) -> TvMotherView? {
        let parts = [(mother.running, "running"), (mother.awaiting, "awaiting"), (mother.failed, "failed")]
            .filter { $0.0 > 0 }.map { "\($0.0) \($0.1)" }
        guard !parts.isEmpty else { return nil }
        let tone: TvTone = lost ? .grey : (mother.awaiting > 0 || mother.failed > 0 ? .amber : .blue)
        let jobs = mother.jobs.filter { $0.name != nil || $0.statusLine != nil }
            .map { TvMotherJobView(id: $0.id, host: $0.host, name: $0.name, statusLine: $0.statusLine) }
        return TvMotherView(summary: parts.joined(separator: " \u{00B7} "), tone: tone, jobs: jobs)
    }

    private func offlineChip(_ host: TvWallHost) -> String {
        host.offlineSinceMs.map { "\(host.host) offline since \(time(Self.date(ms: $0)))" } ?? "\(host.host) offline"
    }

    private func tone(for dot: TvDot, lost: Bool) -> TvTone {
        if lost { return .grey }
        switch dot {
        case .red: return .red
        case .amber: return .amber
        case .green: return .green
        case .grey: return .grey
        }
    }

    // MARK: Words

    private static func countsLine(_ counts: TvHostCounts) -> String {
        let parts = [(counts.blocked, "blocked"), (counts.problem, "problem"),
                     (counts.waiting, "waiting"), (counts.working, "working")]
            .filter { $0.0 > 0 }.map { "\($0.0) \($0.1)" }
        return parts.isEmpty ? "Nothing running" : parts.joined(separator: ", ")
    }

    /// "<1 min", "12 min", "1 h 5 min", "1 d".
    static func duration(seconds: Int64) -> String {
        let minutes = max(seconds, 0) / 60
        if minutes < 1 { return "<1 min" }
        if minutes < 60 { return "\(minutes) min" }
        if minutes < 24 * 60 {
            let (hours, rest) = (minutes / 60, minutes % 60)
            return rest == 0 ? "\(hours) h" : "\(hours) h \(rest) min"
        }
        return "\(minutes / (24 * 60)) d"
    }

    private static func date(ms: Int64) -> Date { Date(timeIntervalSince1970: Double(ms) / 1000) }

    private func time(_ date: Date) -> String {
        let formatter = DateFormatter()
        formatter.locale = locale
        formatter.timeZone = timeZone
        formatter.dateStyle = .none
        formatter.timeStyle = .short
        return formatter.string(from: date)
    }
}

extension TvTileSection {
    /// The fixed order of the sections on the wall.
    fileprivate static let drawOrder: [TvTileSection] = [.now, .waiting, .working]

    fileprivate var title: String {
        switch self {
        case .now: return "Needs you now"
        case .waiting: return "Waiting on you"
        case .working: return "Working"
        }
    }
}

extension TvTileState {
    fileprivate var word: String {
        switch self {
        case .blocked: return "Blocked"
        case .problem: return "Problem"
        case .waiting: return "Waiting"
        case .working: return "Working"
        }
    }
}

// MARK: - Burn-in drift

public struct TvWallOffset: Equatable, Sendable {
    public let x: Double
    public let y: Double
}

/// The whole layout shifts a few points in a slow cycle, so no pixel stays lit for hours. A pure function of
/// the time: a step every 4 minutes (so never longer than 5 between moves) around eight points within 8 pt.
public enum TvWallDrift {
    public static let maxOffset: Double = 8
    static let stepSeconds: TimeInterval = 240

    private static let path: [TvWallOffset] = [
        TvWallOffset(x: 8, y: 0), TvWallOffset(x: 5, y: 5), TvWallOffset(x: 0, y: 8), TvWallOffset(x: -5, y: 5),
        TvWallOffset(x: -8, y: 0), TvWallOffset(x: -5, y: -5), TvWallOffset(x: 0, y: -8), TvWallOffset(x: 5, y: -5),
    ]

    public static func offset(at date: Date) -> TvWallOffset {
        let step = Int((date.timeIntervalSince1970 / stepSeconds).rounded(.down))
        return path[((step % path.count) + path.count) % path.count]
    }
}
