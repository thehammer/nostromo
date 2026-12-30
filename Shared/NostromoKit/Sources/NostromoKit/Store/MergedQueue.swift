// NostromoKit — MergedQueue.swift
//
// The one merged list the phone shows across Macs (Q8, PRD AC52, AC53): Mother jobs and sessions
// from the primary and from every satellite host, "needs you" first and then by recency. Pure: it
// takes the store's collections and returns rows.
//
//   - Every row shows its Mac's name when the list holds rows (live or last-known) from more than
//     one Mac; when every row comes from one Mac, none does. `Hosts` is not consulted for that.
//   - A work host's job and session row is metadata only: its text is built from `ReasonPhrases` and
//     nothing else, so a title, question, branch, repository or session name never reaches it.
//   - A satellite's held decisions and approvals are rows too ("Answer it on your Mac"): the phone
//     answers nothing (B10). Their text is whatever the frame carries, or a fixed phrase when it
//     carries none, so a host's egress profile changing needs no change here.
//   - An open decision of Perri's on a personal Mac is a row (`perriDecision`; a batch is one). It needs the
//     operator here only when this phone can post an answer to it. A work Mac has none.
//   - A scope (`HostScope`) narrows the rows to one kind of Mac or one Mac. Every row then carries
//     its Mac's name unless the scope is a single Mac that is the only one with rows.

import Foundation
import CryptoKit

public struct MergedQueueRow: Identifiable, Equatable {
    public enum Kind: Equatable { case job, session, decision, approval, perriDecision }

    /// `host|kind|id`: a job is identified by `(host, id)`, so two hosts never collide.
    public let id: String
    public let kind: Kind
    /// The satellite's name, or `nil` for the primary's own row.
    public let host: String?
    /// The Mac's name to show on the row, or `nil` when the list is from a single Mac.
    public let hostBadge: String?
    /// A work host's row: fixed phrases only, no drill-in that asks for content.
    public let isMetadataOnly: Bool
    public let needsYou: Bool
    /// The row's main line. For a metadata-only row this is a fixed-vocabulary line.
    public let text: String
    public let recency: Date?
    /// The full job, for a personal-host row that opens the job detail.
    public let job: MotherJob?
    public let session: SessionInfo?
    /// A line under the row's text, for a row that points at the Mac (`Answer it on your Mac`).
    public let footnote: String?
    /// The row's host is not connected: it is what that host last said, shown dimmed.
    public let isLastKnown: Bool
    /// `Last seen 5 minutes ago` for a last-known row.
    public let lastKnownLabel: String?
    /// A job row's Mother state (`running`, `failed`, ...): a fixed vocabulary, so a work host's
    /// metadata-only row carries it too. `nil` for sessions, decisions and approvals.
    public var jobState: String? = nil
    /// An approval row's focus tag (`nil` for a work host's row, which keeps only a short hash in its id).
    public var tag: String? = nil
    /// An approval row's second line (`Waiting for approval on kobe`), above the footnote.
    public var statusLine: String? = nil
    /// What the Mac's list orders a job by: `startedAt ?? createdAt` (never `finishedAt`).
    public var listDate: Date? = nil
    /// A Perri decision row's decision: where a tap goes.
    public var perriDecisionId: String? = nil

    public static func == (a: MergedQueueRow, b: MergedQueueRow) -> Bool {
        a.id == b.id && a.hostBadge == b.hostBadge && a.text == b.text && a.needsYou == b.needsYou
            && a.isMetadataOnly == b.isMetadataOnly && a.recency == b.recency
            && a.footnote == b.footnote && a.isLastKnown == b.isLastKnown
            && a.lastKnownLabel == b.lastKnownLabel && a.jobState == b.jobState && a.listDate == b.listDate
            && a.tag == b.tag && a.statusLine == b.statusLine && a.perriDecisionId == b.perriDecisionId
    }
}

/// One of Perri's open decisions as the merged queue lists it.
public struct PerriDecisionQueueItem: Equatable {
    public let id: String
    public let text: String
    /// This phone could post an answer to it.
    public let canPostHere: Bool
    public let offeredAt: Date

    public init(id: String, text: String, canPostHere: Bool, offeredAt: Date) {
        self.id = id
        self.text = text
        self.canPostHere = canPostHere
        self.offeredAt = offeredAt
    }

    /// nil when nothing waits on the operator: it is not open, or Perri passed the PR over.
    public init?(_ model: PerriDecisionCardModel) {
        guard model.card.state == .open, model.card.recommendation != .skip else { return nil }
        self.init(id: model.card.id, text: model.queueText, canPostHere: model.canPostHere,
                  offeredAt: Date(timeIntervalSince1970: TimeInterval(model.card.offeredAtMs) / 1000))
    }
}

public enum MergedQueue {

    /// `primaryName` labels the primary's rows when a badge is shown. `egress` is what each host
    /// last reported; a host not in it is treated as `work` (the strict reading).
    ///
    /// `scope` is the phone's host filter; `nil` (the original call) shows every Mac with the plain
    /// Q8 badge rule. `hostedDecisions` and `approvalCounts` (host -> tag -> held requests) are the
    /// satellites' only; the primary's own decisions are not rows here, but its approval counts (key `""`)
    /// are. `focusLabels` (host, `""` for the primary -> tag -> label) names a personal host's or the
    /// primary's approval row; a work host's row never uses one. `hosts` says which Macs are
    /// connected, for the last-known marking. `perriDecisions` are Perri's open decisions by satellite.
    public static func rows(primaryJobs: [MotherJob],
                            primarySessions: [SessionInfo],
                            hostedJobs: [String: [MotherJob]],
                            hostedSessions: [String: [SessionInfo]],
                            egress: [String: HostEgress],
                            primaryName: String,
                            hostedDecisions: [String: [HostedDecision]] = [:],
                            approvalCounts: [String: [String: Int]] = [:],
                            focusLabels: [String: [String: String]] = [:],
                            answerHereFocuses: Set<String> = [],
                            perriDecisions: [String: [PerriDecisionQueueItem]] = [:],
                            scope: HostScope? = nil,
                            hosts: [HostEntry] = [],
                            now: Date = Date(),
                            includeSessions: Bool = true) -> [MergedQueueRow] {
        var rows: [MergedQueueRow] = []
        func entry(_ host: String?) -> HostEntry? { hosts.first { $0.name == (host ?? primaryName) } }
        func add(host: String?, jobs: [MotherJob], sessions: [SessionInfo], decisions: [HostedDecision],
                 approvals: [String: Int]) {
            let hostEgress = host.map { egress[$0] ?? .work } ?? .personal
            if let scope, !scope.matches(host: host ?? primaryName, egress: hostEgress) { return }
            let metadataOnly = host != nil && hostEgress == .work
            var added = jobs.map { jobRow($0, host: host, metadataOnly: metadataOnly) }
            if includeSessions { added += sessions.map { sessionRow($0, host: host, metadataOnly: metadataOnly) } }
            if let host { added += decisions.map { decisionRow($0, host: host, metadataOnly: metadataOnly) } }
            let labels = focusLabels[host ?? ""] ?? [:]
            added += approvals.filter { $0.value > 0 }.sorted { $0.key < $1.key }
                .map { approvalRow(tag: $0.key, count: $0.value, host: host, hostName: host ?? primaryName,
                                   label: labels[$0.key], metadataOnly: metadataOnly,
                                   answerHere: host != nil && answerHereFocuses.contains("\(host ?? "")|\($0.key)")) }
            if let host, hostEgress == .personal {
                added += (perriDecisions[host] ?? []).map { perriDecisionRow($0, host: host) }
            }
            let known = entry(host)
            let lastKnown = known.map { !$0.connected } ?? false
            let label = known.flatMap { HostScopeOptions.lastKnownLabel($0, now: now) }
            rows += added.map { $0.with(lastKnown: lastKnown, label: label) }
        }
        add(host: nil, jobs: primaryJobs, sessions: primarySessions, decisions: [],
            approvals: approvalCounts[""] ?? [:])
        let satellites = Set(hostedJobs.keys).union(hostedSessions.keys).union(hostedDecisions.keys)
            .union(approvalCounts.keys.filter { !$0.isEmpty }).union(perriDecisions.keys)
        for host in satellites.sorted() {
            add(host: host, jobs: hostedJobs[host] ?? [], sessions: hostedSessions[host] ?? [],
                decisions: hostedDecisions[host] ?? [], approvals: approvalCounts[host] ?? [:])
        }

        // A badge on every row exactly when rows come from more than one Mac, and always while the
        // scope is a group of Macs rather than one.
        let macs = Set(rows.map { $0.host ?? "" })
        let showBadge = macs.count > 1 || (scope.map { !$0.isSingleHost } ?? false)
        let badged = rows.map { row in
            row.with(hostBadge: showBadge ? (row.host ?? primaryName) : nil)
        }
        return badged.sorted(by: order)
    }

    // MARK: - Private

    private static func order(_ a: MergedQueueRow, _ b: MergedQueueRow) -> Bool {
        if a.needsYou != b.needsYou { return a.needsYou }
        switch (a.recency, b.recency) {
        case let (x?, y?) where x != y: return x > y
        case (_?, nil): return true
        case (nil, _?): return false
        default: return a.id < b.id
        }
    }

    private static func jobRow(_ job: MotherJob, host: String?, metadataOnly: Bool) -> MergedQueueRow {
        let needs = !MotherNeedsYouProducer.items(from: [job]).isEmpty
        let text: String
        if metadataOnly {
            let status = needs ? ReasonPhrases.reason(pausedReason: job.pausedReason, activity: job.crew.activity)
                               : job.state
            text = ReasonPhrases.jobLine(id: job.id, status: status)
        } else {
            text = job.title.isEmpty ? job.id : job.title
        }
        let when = [job.finishedAt, job.startedAt, job.createdAt].compactMap { $0 }.compactMap(parse).first
        return MergedQueueRow(id: "\(host ?? "")|job|\(job.id)", kind: .job, host: host, hostBadge: nil,
                              isMetadataOnly: metadataOnly, needsYou: needs, text: text, recency: when,
                              job: metadataOnly ? nil : job, session: nil, footnote: nil,
                              isLastKnown: false, lastKnownLabel: nil, jobState: job.state,
                              listDate: [job.startedAt, job.createdAt].compactMap { $0 }.compactMap(parse).first)
    }

    private static func sessionRow(_ session: SessionInfo, host: String?, metadataOnly: Bool) -> MergedQueueRow {
        let state = session.state.rawValue
        let text = metadataOnly ? ReasonPhrases.sessionLine(agentName: session.agentName, state: state)
                                : "\(session.agentName) · \(state)"
        // A work host's tag is the daemon's pseudonym, but nothing of a work host's is used raw: the id
        // carries a short hash of it.
        let tagPart = metadataOnly ? shortHash(session.tag) : session.tag
        return MergedQueueRow(id: "\(host ?? "")|session|\(tagPart)", kind: .session, host: host, hostBadge: nil,
                              isMetadataOnly: metadataOnly, needsYou: false, text: text, recency: nil,
                              job: nil, session: metadataOnly ? nil : session, footnote: nil,
                              isLastKnown: false, lastKnownLabel: nil)
    }

    /// A decision a satellite is holding. It needs the operator, and the phone cannot answer it.
    private static func decisionRow(_ decision: HostedDecision, host: String, metadataOnly: Bool) -> MergedQueueRow {
        let text = decision.prompt.isEmpty ? ReasonPhrases.decisionLine : decision.prompt
        return MergedQueueRow(id: "\(host)|decision|\(decision.requestId)", kind: .decision, host: host,
                              hostBadge: nil, isMetadataOnly: false, needsYou: true, text: text, recency: nil,
                              job: nil, session: nil, footnote: answerLine(host: host, metadataOnly: metadataOnly),
                              isLastKnown: false, lastKnownLabel: nil)
    }

    private static func perriDecisionRow(_ item: PerriDecisionQueueItem, host: String) -> MergedQueueRow {
        MergedQueueRow(id: "\(host)|perri|\(item.id)", kind: .perriDecision, host: host, hostBadge: nil,
                       isMetadataOnly: false, needsYou: item.canPostHere, text: item.text, recency: item.offeredAt,
                       job: nil, session: nil,
                       footnote: item.canPostHere ? ActCopy.answerHere : ReasonPhrases.answerOn(host: host),
                       isLastKnown: false, lastKnownLabel: nil, listDate: item.offeredAt, perriDecisionId: item.id)
    }

    /// The permission requests a focus holds: only a count. A personal host's or the primary's row is
    /// named by the focus label the Sessions tab shows; a work host's is a fixed phrase, no label.
    private static func approvalRow(tag: String, count: Int, host: String?, hostName: String, label: String?,
                                    metadataOnly: Bool, answerHere: Bool) -> MergedQueueRow {
        let tagPart = metadataOnly ? shortHash(tag) : tag
        // A built-in has no Sessions row, so no label and no chat to open: it gets its plain name and
        // no tap target (the footnote still says where to answer).
        let builtIn = metadataOnly ? nil : builtInFocusName(tag: tag)
        let text = metadataOnly ? ReasonPhrases.sessionOnHostWaiting(host: hostName, count: count)
                                : (label ?? builtIn ?? ReasonPhrases.agentFallback)
        let status = metadataOnly ? nil : "\(ReasonPhrases.waitingForApproval(count: count)) on \(hostName)"
        return MergedQueueRow(id: "\(host ?? "")|approval|\(tagPart)", kind: .approval, host: host, hostBadge: nil,
                              isMetadataOnly: metadataOnly, needsYou: true,
                              text: text, recency: nil,
                              job: nil, session: nil,
                              // Only a personal host, where this phone holds Act and the gate was open.
                              footnote: answerHere && !metadataOnly ? ActCopy.answerHere : answerLine(host: host, metadataOnly: metadataOnly),
                              isLastKnown: false, lastKnownLabel: nil,
                              tag: (metadataOnly || builtIn != nil) ? nil : tag, statusLine: status)
    }

    /// Where to answer: a personal satellite's row names its host (the row's own host, as the Sessions list
    /// names it). The primary's rows (no host name of their own to show) and a work host's rows (metadata
    /// only, nothing new revealed) keep "your Mac".
    private static func answerLine(host: String?, metadataOnly: Bool) -> String {
        ReasonPhrases.answerOn(host: metadataOnly ? nil : host)
    }

    private static func shortHash(_ text: String) -> String {
        SHA256.hash(data: Data(text.utf8)).prefix(4).map { String(format: "%02x", $0) }.joined()
    }

    private static func parse(_ iso: String) -> Date? { ISO8601Timestamp.parse(iso) }
}

extension MergedQueueRow {
    fileprivate func with(hostBadge: String?) -> MergedQueueRow {
        MergedQueueRow(id: id, kind: kind, host: host, hostBadge: hostBadge, isMetadataOnly: isMetadataOnly,
                       needsYou: needsYou, text: text, recency: recency, job: job, session: session,
                       footnote: footnote, isLastKnown: isLastKnown, lastKnownLabel: lastKnownLabel,
                       jobState: jobState, tag: tag, statusLine: statusLine, listDate: listDate,
                       perriDecisionId: perriDecisionId)
    }

    fileprivate func with(lastKnown: Bool, label: String?) -> MergedQueueRow {
        MergedQueueRow(id: id, kind: kind, host: host, hostBadge: hostBadge, isMetadataOnly: isMetadataOnly,
                       needsYou: needsYou, text: text, recency: recency, job: job, session: session,
                       footnote: footnote, isLastKnown: lastKnown, lastKnownLabel: label,
                       jobState: jobState, tag: tag, statusLine: statusLine, listDate: listDate,
                       perriDecisionId: perriDecisionId)
    }
}
