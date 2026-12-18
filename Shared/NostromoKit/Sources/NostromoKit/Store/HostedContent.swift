// NostromoKit — HostedContent.swift
//
// What a satellite's Focuses and Perri frames become on the phone (W11 slice 2): per-host state the
// store keeps, and pure builders that turn it into the sections the views draw, under a `HostScope`.
//
//   - Everything is keyed by (host, tag): a satellite's focus tag may equal the primary's.
//   - Nothing here asks whether a host is `work` or `personal`. A row shows the fields its frame
//     carries and a fixed phrase for a field it does not, so when a host's egress profile changes on
//     the daemon the phone follows with no change here.
//   - Everything is read-only. There is no action, and no row opens a transcript, pane or terminal.

import Foundation

// MARK: - Per-host state

/// A satellite's Perri state: the queue, the rows it keeps out of Needs you, the curation block (counts,
/// store, mirror) and the PR under review per focus tag.
public struct HostedPerriState: Equatable {
    public var queue: [PrQueueItem]
    public var hidden: [PrQueueItem]
    public var curation: PerriQueueCuration?
    public var currents: [String: PrSnapshot]

    public init(queue: [PrQueueItem] = [], hidden: [PrQueueItem] = [], curation: PerriQueueCuration? = nil,
                currents: [String: PrSnapshot] = [:]) {
        self.queue = queue
        self.hidden = hidden
        self.curation = curation
        self.currents = currents
    }

    /// Every row the satellite listed.
    var allRows: [PrQueueItem] { queue + hidden }
}

/// A decision a satellite holds for the operator. The phone shows that it exists and answers nothing.
public struct HostedDecision: Equatable, Identifiable {
    public let host: String
    public let tag: String
    public let requestId: String
    /// The question, as the frame carried it (empty when the host sends none).
    public let prompt: String
    /// The rest of the card, as the frame carried it, for the decision card.
    public let detail: String?
    public let choices: [DecisionChoice]
    public let deadlineMs: UInt64?
    public let youMayAnswer: Bool
    public let staysOnHost: DecisionStaysOnHost?

    public var id: String { "\(host)|\(requestId)" }

    public init(host: String, tag: String, requestId: String, prompt: String, detail: String? = nil,
                choices: [DecisionChoice] = [], deadlineMs: UInt64? = nil, youMayAnswer: Bool = false,
                staysOnHost: DecisionStaysOnHost? = nil) {
        self.host = host
        self.tag = tag
        self.requestId = requestId
        self.prompt = prompt
        self.detail = detail
        self.choices = choices
        self.deadlineMs = deadlineMs
        self.youMayAnswer = youMayAnswer
        self.staysOnHost = staysOnHost
    }
}

// MARK: - Focuses

/// One Mac's focuses, for the Focuses list.
public struct FocusHostSection: Identifiable {
    public let host: HostEntry
    /// The Mac's name to show above its rows, or `nil` when the list is one Mac and the scope says so.
    public let title: String?
    public let lastKnownLabel: String?
    public let rows: [FocusRow]
    /// The Mac's sessions by tag, for the state badges.
    public let sessions: [String: SessionInfo]

    public var id: String { host.id }
    public var isLastKnown: Bool { !host.connected }
}

public enum HostedFocuses {

    /// The Macs' focus sections, the primary first, narrowed by `scope`. A Mac with no focuses has no
    /// section. `primaryPR` and `hostedPerri` say which PR each focus has under review.
    public static func sections(primaryFocuses: [FocusMeta],
                                primarySessions: [String: SessionInfo],
                                primaryPR: (String) -> (repo: String?, number: Int?),
                                hostedFocuses: [String: [FocusMeta]],
                                hostedSessions: [String: [SessionInfo]],
                                hostedPerri: [String: HostedPerriState],
                                hosts: [HostEntry],
                                scope: HostScope,
                                now: Date = Date()) -> [FocusHostSection] {
        var built: [(host: HostEntry, rows: [FocusRow], sessions: [String: SessionInfo])] = []
        for host in HostScopeOptions.ordered(hosts) where scope.matches(host: host.name, egress: host.egress) {
            if host.isPrimary {
                let rows = buildFocusRows(
                    primaryFocuses.filter { !isBuiltInFocus(tag: $0.tag, agentName: $0.agentName) },
                    prFor: primaryPR)
                if !rows.isEmpty { built.append((host, rows, primarySessions)) }
                continue
            }
            let focuses = Self.unique(hostedFocuses[host.name] ?? [])
                .filter { !isBuiltInFocus(tag: $0.tag, agentName: $0.agentName) }
            guard !focuses.isEmpty else { continue }
            let perri = hostedPerri[host.name]
            let rows = withoutInventedOrgs(
                buildFocusRows(focuses) { tag in
                    let pr = perri?.currents[tag]
                    return (pr?.repo, pr?.prNumber)
                }, focuses: focuses)
            let sessions = Dictionary((hostedSessions[host.name] ?? []).map { ($0.tag, $0) },
                                      uniquingKeysWith: { _, last in last })
            built.append((host, rows, sessions))
        }
        let showTitle = built.count > 1 || !scope.isSingleHost
        return built.map {
            FocusHostSection(host: $0.host, title: showTitle ? $0.host.name : nil,
                             lastKnownLabel: HostScopeOptions.lastKnownLabel($0.host, now: now),
                             rows: $0.rows, sessions: $0.sessions)
        }
    }

    /// A focus list carries each tag once; the last entry for a tag wins (as for the primary's list).
    private static func unique(_ focuses: [FocusMeta]) -> [FocusMeta] {
        var seen: [String: FocusMeta] = [:]
        for focus in focuses { seen[focus.tag] = focus }
        return focuses.compactMap { seen.removeValue(forKey: $0.tag) }
    }

    /// `buildFocusRows` files a focus with no org under "Personal". A host that sent no org and no
    /// project for any focus has told us nothing about orgs, so no org header is invented for it.
    private static func withoutInventedOrgs(_ rows: [FocusRow], focuses: [FocusMeta]) -> [FocusRow] {
        let hasOrgInfo = focuses.contains { ($0.org?.isEmpty == false) || $0.projectName != nil }
        guard !hasOrgInfo else { return rows }
        return rows.filter { if case .orgHeader = $0 { return false } else { return true } }
    }
}

// MARK: - Perri

/// One PR row from a satellite's queue.
public struct HostedPerriRow: Identifiable, Equatable {
    public let id: String
    public let host: String
    /// The block the row is in: the daemon's `group`, and Needs you for one it did not say or this build
    /// does not know.
    public let section: PerriQueueSection
    /// The row as the daemon sent it, for the words (`PerriQueueRowText`) and for an action's target.
    public let item: PrQueueItem
    /// The title the frame carried, or the fixed `PR #N · …` line when it carried none.
    public let text: String
    /// The repository (a real name, or the host's `r-xxxxxxxx` token) and the author, when present.
    public let secondary: String?
    public let ciState: CiState
    /// The repository is the host's pseudonymous token, not a name.
    public let isPseudonymous: Bool
    /// Where the PR is on GitHub. `nil` for a pseudonymous row, an empty URL or anything but https.
    public let url: URL?

    /// `repo#number`, which names the PR whichever Mac lists it.
    public var prKey: String { "\(item.repo)#\(item.number)" }
}

/// One Mac's Perri queue.
public struct PerriHostSection: Identifiable, Equatable {
    public let host: HostEntry
    public let title: String?
    public let lastKnownLabel: String?
    public let rows: [HostedPerriRow]
    /// The host's counts, revision, store and mirror, when its frame carried them.
    public let curation: PerriQueueCuration?

    public var id: String { host.id }
    public var isLastKnown: Bool { !host.connected }

    /// Writes are signed for the primary, so a satellite's row takes one only when the primary keeps that
    /// satellite's states (`replica`). A work Mac (`off`), a satellite that keeps its own states (`home`) and
    /// one that says nothing or something unknown about its store are shown, never written to.
    public var isReadOnly: Bool { curation?.store != .replica }

    /// The rows in their blocks, in the fixed order; a block with no rows is left out.
    public var groups: [PerriHostGroup] {
        PerriQueueSection.order.compactMap { section in
            let inSection = rows.filter { $0.section == section }
            return inSection.isEmpty ? nil : PerriHostGroup(section: section, rows: inSection)
        }
    }

    /// The header line over the section, from the host's own counts, or from its rows when it sent none.
    public var headerLine: String { PerriQueueWording.headerLine(curation?.counts ?? QueueCounts.of(rows.map(\.item))) }

    /// The Needs you rows.
    public var needsYou: [HostedPerriRow] { rows.filter { $0.section == .needsYou } }
}

public struct PerriHostGroup: Identifiable, Equatable {
    public let section: PerriQueueSection
    public let rows: [HostedPerriRow]
    public var id: String { section.rawValue }
    public var title: String { section.title }
}

public enum HostedPerri {

    /// `r-` and eight lower-case hex: the token a `work` host puts where a repository name was.
    public static func isPseudonymousRepo(_ repo: String) -> Bool {
        guard repo.hasPrefix("r-") else { return false }
        let hex = repo.dropFirst(2)
        return hex.count == 8 && hex.allSatisfy { "0123456789abcdef".contains($0) }
    }

    /// The satellites' Perri sections narrowed by `scope`, in host order. The primary's own queue is
    /// not part of this: the Perri tab draws it as it always has.
    public static func sections(hostedPerri: [String: HostedPerriState],
                                hosts: [HostEntry],
                                scope: HostScope,
                                includePrimary: Bool,
                                now: Date = Date()) -> [PerriHostSection] {
        let visible = HostScopeOptions.ordered(hosts).filter {
            !$0.isPrimary && scope.matches(host: $0.name, egress: $0.egress)
        }
        let withRows = visible.filter { !(hostedPerri[$0.name]?.allRows.isEmpty ?? true) }
        let showTitle = withRows.count + (includePrimary ? 1 : 0) > 1 || !scope.isSingleHost
        return withRows.map { host in
            let state = hostedPerri[host.name] ?? HostedPerriState()
            return PerriHostSection(host: host, title: showTitle ? host.name : nil,
                                    lastKnownLabel: HostScopeOptions.lastKnownLabel(host, now: now),
                                    rows: rows(host: host.name, queue: state.allRows), curation: state.curation)
        }
    }

    /// The rows in the fixed block order, and within a block the daemon's order. A PR a host lists twice is
    /// listed once.
    static func rows(host: String, queue: [PrQueueItem]) -> [HostedPerriRow] {
        var seen = Set<String>()
        let unique = queue.filter { seen.insert("\($0.repo)#\($0.number)").inserted }
        let rows = unique.map { row($0, host: host, waiting: unique.count) }
        return PerriQueueSection.order.flatMap { section in rows.filter { $0.section == section } }
    }

    private static func row(_ item: PrQueueItem, host: String, waiting: Int) -> HostedPerriRow {
        let pseudonymous = isPseudonymousRepo(item.repo)
        let text = item.title.isEmpty
            ? ReasonPhrases.prLine(number: item.number, sizeChangedLines: item.changedLines, waiting: waiting)
            : item.title
        let secondary = [item.repo, item.author].filter { !$0.isEmpty }.joined(separator: " · ")
        return HostedPerriRow(id: "\(host)|\(item.id)", host: host, section: PerriQueueSection.of(item.group),
                              item: item, text: text, secondary: secondary.isEmpty ? nil : secondary,
                              ciState: item.ciState, isPseudonymous: pseudonymous,
                              url: pseudonymous ? nil : httpsURL(item.url))
    }

    /// An `https` URL, or nil.
    public static func httpsURL(_ text: String) -> URL? {
        guard !text.isEmpty, let url = URL(string: text), url.scheme?.lowercased() == "https" else { return nil }
        return url
    }
}
