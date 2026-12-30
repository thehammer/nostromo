// NostromoKit — WatchNeedsYou.swift
//
// The Apple Watch's one list, "what needs you", built from a snapshot's frames. Pure; the clock is
// injected. Also the one summary rule (`NeedsYouRule`), shared with the complication and the Apple TV.
//
//   - The count is `push_waiting.badge`, the phone's app-icon badge. With no `push_waiting` frame it is
//     unknown (`nil`), never 0, and nothing claims "nothing waiting".
//   - Rows come only from `push_waiting`, so the watch never shows an item the phone's `WaitingList` does
//     not. Their words are a focus label, fixed phrases and a host: never a prompt, a view name, a job
//     title, a repository or a PR reference.
//   - A work host (or a satellite whose kind is unknown) gets the agent's fixed name, never a focus label.
//   - A session the sharing rule withholds arrives with no label, so it reads as agent and host.
//   - Red is a waiting approval or a session with a problem; amber is anything else waiting.
//   - The primary lists an approval only to a watch that may answer it. An `approval_pending` count with no
//     approval row for its host is still said, from the count alone, and is never quiet.
//   - A busy primary lists only the items that fit (`badge` stays the true total): the list says how many
//     are only on the iPhone, and a host with no rows is then never "nothing waiting".

import Foundation

public enum NeedsYouState: String, Codable, Equatable, Sendable {
    case red, amber, quiet
    /// No waiting list, and nothing else to go on: never to be shown as all clear.
    case unknown
}

/// The one summary rule.
public enum NeedsYouRule {
    public static func state(waiting: [PushWaitingItemWire], sessions: [SessionInfo]) -> NeedsYouState {
        if waiting.contains(where: isRed) || sessions.contains(where: hasProblem) { return .red }
        return waiting.isEmpty ? .quiet : .amber
    }

    /// An unknown kind's `kind` is a placeholder, so it is never red.
    static func isRed(_ item: PushWaitingItemWire) -> Bool { !item.isGeneric && item.kind == .approval }

    /// Problems counted since the session's epoch. Counters the daemon did not send are unknown, not zero.
    static func hasProblem(_ session: SessionInfo) -> Bool { (session.activity?.problems ?? 0) > 0 }
}

/// What the watch reads out of a snapshot's frames. A frame with no host is the primary's (key `""`).
public struct WatchSnapshotContent {
    /// `nil` when the snapshot carried no `push_waiting` frame: unknown, not empty.
    public private(set) var waiting: [PushWaitingItemWire]?
    public private(set) var badge: Int?
    private(set) var hosts: [HostInfoWire]?
    private(set) var sessions: [String: [SessionInfo]] = [:]
    private(set) var focuses: [String: [FocusMeta]] = [:]
    private(set) var jobs: [String: [MotherJob]] = [:]
    /// `host|requestId` -> the focus tag of a held decision.
    private(set) var decisionTags: [String: String] = [:]
    /// The satellites any frame is stamped with.
    private(set) var stampedHosts: Set<String> = []
    /// `host|tag` -> approvals held for a human, from `approval_pending`.
    private var approvalCounts: [String: Int] = [:]

    public init(frames: [HostedServerMsg]) {
        for frame in frames {
            let host = frame.host ?? ""
            if let stamped = frame.host, HostName.isValid(stamped) { stampedHosts.insert(stamped) }
            switch frame.msg {
            case .pushWaiting(let items, let count):
                waiting = items
                badge = count
            case .hosts(let list):
                hosts = list.filter { HostName.isValid($0.name) }
            case .sessionListResp(let list):
                sessions[host] = list
            case .focusListResp(let list), .focusRegistryUpdated(let list):
                focuses[host] = list
            case .motherJobs(let list):
                jobs[host] = list
            case .approvalPending(let tag, let count):
                approvalCounts["\(host)|\(tag)"] = count
            case .decisionRequest(let tag, let requestId, _, _, _, _, _, _, _):
                decisionTags["\(host)|\(requestId)"] = tag
            default:
                break
            }
        }
    }

    /// The hosts with an approval held (`""` is the primary).
    var hostsHoldingApprovals: Set<String> {
        Set(approvalCounts.filter { $0.value > 0 }.map { String($0.key.prefix { $0 != "|" }) })
    }

    var state: NeedsYouState {
        if !hostsHoldingApprovals.isEmpty { return .red }
        var state = NeedsYouRule.state(waiting: waiting ?? [], sessions: sessions.values.flatMap { $0 })
        if state == .quiet && unlisted > 0 { state = .amber }
        return state == .quiet && waiting == nil ? .unknown : state
    }

    /// Items the badge counts that the snapshot had no room to list.
    var unlisted: Int { max(0, (badge ?? 0) - (waiting?.count ?? 0)) }
}

public struct WatchNeedsYou: Equatable {

    /// Red and amber differ in shape as well as colour.
    public enum Shape: Equatable { case filled, outline }

    public struct Row: Identifiable, Equatable {
        public let id: String
        /// The `push_waiting` items this row stands for (a host's reviews share one row).
        public let itemRefs: [String]
        public let level: NeedsYouState
        public let shape: Shape
        public let host: String
        /// `label`, `why` and `detail` are `nil` when redacted.
        public let label: String?
        public let why: String?
        /// `Details stay on kobe.` on a work host's row.
        public let detail: String?
        public let since: Date?
    }

    public struct Section: Identifiable, Equatable {
        /// `""` for the primary, else the satellite's name.
        public let id: String
        public let host: String
        public let rows: [Row]
        public let level: NeedsYouState
        /// The one line for a host with no rows, or one the primary has not heard from.
        public let line: String?
        public let isUnheard: Bool
        /// `Last seen 2 hours ago`, for an unheard host.
        public let lastKnownLabel: String?
    }

    public let sections: [Section]
    public let count: Int?
    public let state: NeedsYouState
    /// `12 more on your iPhone`, when fewer items are listed than `count` says.
    public let more: String?
    private let primaryName: String

    /// The number to draw: none for an unknown count, and never "0".
    public var countText: String? {
        guard let count, count > 0 else { return nil }
        return String(count)
    }

    /// The section a tapped notification's `host` names; the primary also answers to the first label of
    /// its pairing name.
    public func sectionID(forHost host: String?) -> String? {
        guard let host = host?.lowercased(), !host.isEmpty else { return nil }
        if let section = sections.first(where: { $0.id == host || $0.host.lowercased() == host }) {
            return section.id
        }
        return Self.firstLabel(primaryName) == host ? "" : nil
    }

    public static func make(content: WatchSnapshotContent, primaryName: String, roster: HostRoster,
                            redacted: Bool, now: Date) -> WatchNeedsYou {
        var roster = roster
        if let hosts = content.hosts { roster.apply(hosts) }
        let satellites = Set(roster.records.keys).union(content.stampedHosts)

        var waiting: [String: [PushWaitingItemWire]] = [:]
        for item in content.waiting ?? [] {
            waiting[satellites.contains(item.host) ? item.host : "", default: []].append(item)
        }

        let held = Set(content.hostsHoldingApprovals.map { satellites.contains($0) ? $0 : "" })
        let builder = Builder(content: content, redacted: redacted)
        let unlisted = content.unlisted

        func section(id: String, name: String, isWork: Bool, isUnheard: Bool, lastKnown: String?) -> Section {
            let rows = builder.rows(waiting[id] ?? [], section: id, isWork: isWork)
            let troubled = (content.sessions[id] ?? []).contains(where: NeedsYouRule.hasProblem)
            let hasApprovalRow = rows.contains { $0.level == .red }
            let unlistedApproval = held.contains(id) && !hasApprovalRow
            let level: NeedsYouState = troubled || hasApprovalRow || unlistedApproval
                ? .red : (rows.isEmpty ? .quiet : .amber)
            let line: String?
            if isUnheard {
                line = "\(name): not heard from"
            } else if unlistedApproval {
                line = "\(name): approval waiting, see iPhone"
            } else if !rows.isEmpty {
                line = nil
            } else if unlisted > 0 {
                line = troubled ? "\(name): a session has a problem" : "\(name): see your iPhone"
            } else if content.waiting == nil {
                line = "\(name): waiting list not available"
            } else if troubled {
                line = "\(name): nothing waiting, a session has a problem"
            } else {
                line = "\(name): nothing waiting"
            }
            return Section(id: id, host: name, rows: rows, level: level, line: line,
                           isUnheard: isUnheard, lastKnownLabel: isUnheard ? lastKnown : nil)
        }

        var sections = [section(id: "", name: primaryName, isWork: false,
                                isUnheard: false, lastKnown: nil)]
        // Without a `hosts` frame nothing says who is connected, so nobody is called unheard.
        let entries = roster.entries(primaryName: primaryName, hostsWithContent: satellites, linkLive: true)
        for entry in entries where !entry.isPrimary {
            sections.append(section(id: entry.name, name: entry.name, isWork: entry.egress == .work,
                                    isUnheard: content.hosts != nil && !entry.connected,
                                    lastKnown: HostScopeOptions.lastKnownLabel(entry, now: now)))
        }

        return WatchNeedsYou(sections: sections.sorted(by: order), count: content.badge,
                             state: content.state,
                             more: unlisted > 0 ? "\(unlisted) more on your iPhone" : nil,
                             primaryName: primaryName)
    }

    // MARK: - Private

    private static func firstLabel(_ name: String) -> String {
        String(name.prefix { $0 != "." }).lowercased()
    }

    /// Red, then amber, then quiet, then quiet and unheard; oldest first; the primary, then by name.
    private static func order(_ a: Section, _ b: Section) -> Bool {
        func rank(_ s: Section) -> Int {
            switch s.level {
            case .red: return 0
            case .amber: return 1
            case .quiet, .unknown: return s.isUnheard ? 3 : 2
            }
        }
        if rank(a) != rank(b) { return rank(a) < rank(b) }
        let oldestA = a.rows.compactMap(\.since).min() ?? .distantFuture
        let oldestB = b.rows.compactMap(\.since).min() ?? .distantFuture
        if oldestA != oldestB { return oldestA < oldestB }
        return a.id < b.id
    }

    private struct Builder {
        let content: WatchSnapshotContent
        let redacted: Bool

        func rows(_ items: [PushWaitingItemWire], section: String, isWork: Bool) -> [Row] {
            let reviews = items.filter(isReview)
            var rows = items.filter { !isReview($0) }.map { item in
                row(id: item.id, items: [item], label: label(item, section: section, isWork: isWork),
                    why: why(item, section: section), isWork: isWork)
            }
            if !reviews.isEmpty {
                let noun = reviews.count == 1 ? "review" : "reviews"
                // With items left out, some of them may be reviews too.
                let why = content.unlisted > 0 ? "At least \(reviews.count) \(noun) waiting"
                    : "\(reviews.count) \(noun) waiting"
                rows.append(row(id: "reviews|\(section)", items: reviews, label: "Perri",
                                why: why, isWork: isWork))
            }
            return rows.sorted { a, b in
                if a.level != b.level { return a.level == .red }
                let x = a.since ?? .distantFuture, y = b.since ?? .distantFuture
                return x != y ? x < y : a.id < b.id
            }
        }

        private func isReview(_ item: PushWaitingItemWire) -> Bool { !item.isGeneric && item.kind == .review }

        private func row(id: String, items: [PushWaitingItemWire], label: String, why: String,
                         isWork: Bool) -> Row {
            let red = items.contains(where: NeedsYouRule.isRed)
            let host = items.first?.host ?? ""
            return Row(id: id, itemRefs: items.map(\.itemRef), level: red ? .red : .amber,
                       shape: red ? .filled : .outline, host: host,
                       label: redacted ? nil : label,
                       why: redacted ? nil : why,
                       detail: redacted || !isWork ? nil : ReasonPhrases.detailsStayOn(host),
                       since: items.compactMap(\.since).min())
        }

        private func label(_ item: PushWaitingItemWire, section: String, isWork: Bool) -> String {
            let asking = ReasonPhrases.agent(item.agentClass)
            if item.isGeneric { return asking }
            if item.kind == .mother { return "Mother" }
            if isWork { return asking }
            let tag = item.tag ?? item.requestId.flatMap { content.decisionTags["\(section)|\($0)"] }
            guard let tag else { return asking }
            if let focus = content.focuses[section]?.first(where: { $0.tag == tag }) {
                if let label = FocusLabel.normalized(focus.label) { return label }
                if !focus.agentName.isEmpty { return focus.agentName.capitalized }
            }
            return builtInFocusName(tag: tag) ?? asking
        }

        private func why(_ item: PushWaitingItemWire, section: String) -> String {
            if item.isGeneric { return "Needs your Mac" }
            switch item.kind {
            case .approval:
                let host = ReasonPhrases.hostText(item.host) ?? "your Mac"
                return "Waiting for approval: answer it on your iPhone or \(host)"
            case .decision:
                return "Asked a question"
            case .mother:
                let job = content.jobs[section]?.first { job in
                    ReasonPhrases.jobRef(job.id).map { "Job \($0)" == item.ref } ?? false
                }
                let reason = ReasonPhrases.reason(pausedReason: job?.pausedReason, activity: job?.crew.activity)
                return reason.prefix(1).uppercased() + reason.dropFirst()
            case .review:
                return "1 review waiting"
            }
        }
    }
}
