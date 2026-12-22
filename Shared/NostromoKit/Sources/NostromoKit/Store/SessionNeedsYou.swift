// NostromoKit — SessionNeedsYou.swift
//
// What the Sessions tab says about the sessions that need the operator: a pending `ask_decision` or a
// permission approval, on the row of the session that asked. Pure.
//
// A row is keyed by (host identity, tag). The host identity is `""` for the primary's own section and the
// satellite's name otherwise; a `push_waiting` item that names the primary maps to `""`.
//
// Two sources, never both for one row: with a push model (`push_waiting` and `departed`) the rows agree with
// the Sessions badge by construction; without one (the legacy transport, push off) the store's own lists
// (`pendingDecisions`, `hostedDecisions`, `approvalCounts`) stand in. Items that match no row (generic, no
// tag, a host with no section in the current scope) are kept in `other`, so none is lost: the Sessions tab
// draws them under "Also needs you".

import Foundation

public struct SessionNeedsYou: Equatable {

    public struct Key: Hashable, Sendable {
        /// `""` for the primary's section, else the satellite's name.
        public let host: String
        public let tag: String

        public init(host: String, tag: String) {
            self.host = host
            self.tag = tag
        }
    }

    /// One thing a session row says.
    public struct Need: Equatable, Identifiable {
        public enum Kind: Equatable {
            case decision(requestId: String?)
            case approval(count: Int)
            /// How an item ended in the last 10 minutes: "Answered from iPhone", "Timed out".
            case ended(how: String)
        }

        public let id: String
        public let kind: Kind
        /// The host as the item names it, for opening the decision or the approval.
        public let host: String
        public let itemRef: String
        /// This phone may answer it here.
        public let mayAnswer: Bool
        /// `Answer it on tokyo` when it may not be answered here.
        public let footnote: String?

        /// The Answer control exists: this phone may answer and there is a card or an approval to open.
        public var canAnswerHere: Bool {
            switch kind {
            case .decision(let requestId): return mayAnswer && requestId != nil
            case .approval: return mayAnswer
            case .ended: return false
            }
        }

        public var isApproval: Bool {
            if case .approval = kind { return true }
            return false
        }

        public var isEnded: Bool {
            if case .ended = kind { return true }
            return false
        }

        /// The fixed phrase a row shows for a live need; the ended line for an ended one.
        public var line: String {
            switch kind {
            case .decision: return ReasonPhrases.decisionWaiting
            case .approval(let count): return ReasonPhrases.waitingForApproval(count: count)
            case .ended(let how): return how
            }
        }

        public init(id: String, kind: Kind, host: String, itemRef: String, mayAnswer: Bool, footnote: String?) {
            self.id = id
            self.kind = kind
            self.host = host
            self.itemRef = itemRef
            self.mayAnswer = mayAnswer
            self.footnote = footnote
        }
    }

    /// The needs of each row: live decisions, then the approval, then an ended line.
    public let byRow: [Key: [Need]]
    /// Session items that match no row, for "Also needs you".
    public let other: [WaitingList.Row]

    public var isEmpty: Bool { byRow.isEmpty && other.isEmpty }

    public func needs(host: String, tag: String) -> [Need] { byRow[Key(host: host, tag: tag)] ?? [] }

    /// The approval count the row shows (0 when the row has no approval need).
    public func approvalCount(host: String, tag: String) -> Int {
        for need in needs(host: host, tag: tag) {
            if case .approval(let count) = need.kind { return count }
        }
        return 0
    }

    // MARK: - From the primary's `push_waiting`

    /// `rows` are the (host identity, tag) pairs the Sessions tab draws now. `primaryName` is the paired
    /// Mac's own name; `nil` maps nothing to the primary's section, so its items land in `other`.
    public static func make(waiting: [PushWaitingItemWire], departed: [PushDepartedItem], primaryName: String?,
                            rows: Set<Key>, display: WaitingList.Display = .init(), now: Date) -> SessionNeedsYou {
        let list = WaitingList.make(waiting: waiting, departed: departed, display: display, home: .sessions, now: now)
        var byRow: [Key: [Need]] = [:]
        var other: [WaitingList.Row] = []

        var approvals: [Key: [WaitingList.Row]] = [:]
        for row in list.answerHere + list.needsMac {
            guard let tag = row.tag, !tag.isEmpty else { other.append(row); continue }
            let key = Key(host: identity(of: row.host, primaryName: primaryName), tag: tag)
            guard rows.contains(key) else { other.append(row); continue }
            switch row.kind {
            case .approval: approvals[key, default: []].append(row)
            default:
                byRow[key, default: []].append(Need(
                    id: row.id, kind: .decision(requestId: row.requestId), host: row.host, itemRef: row.itemRef,
                    mayAnswer: row.footnote == nil, footnote: row.footnote))
            }
        }
        for (key, group) in approvals {
            guard let first = group.first else { continue }
            let mayAnswer = group.allSatisfy { $0.footnote == nil }
            byRow[key, default: []].append(Need(
                id: first.id, kind: .approval(count: group.count), host: first.host, itemRef: first.itemRef,
                mayAnswer: mayAnswer, footnote: group.compactMap(\.footnote).first))
        }
        for gone in list.ended {
            guard let tag = gone.tag, !tag.isEmpty else { continue }
            let key = Key(host: identity(of: gone.host, primaryName: primaryName), tag: tag)
            guard rows.contains(key) else { continue }
            byRow[key, default: []].append(Need(
                id: gone.id, kind: .ended(how: gone.how), host: gone.host, itemRef: gone.itemRef,
                mayAnswer: false, footnote: nil))
        }
        return SessionNeedsYou(byRow: byRow.mapValues(ordered), other: other.sorted { $0.id < $1.id })
    }

    // MARK: - From the store (no push model)

    /// What the store itself holds: the primary's `pendingDecisions` (by tag), each satellite's
    /// `hostedDecisions` and every host's `approvalCounts`. Approvals carry no item to route, so they say
    /// how many wait and offer no Answer control; as an `other` row they carry the "Answer it on ..." footnote.
    public static func make(pendingDecisions: [PendingDecision], hostedDecisions: [String: [HostedDecision]],
                            approvalCounts: [String: [String: Int]], primaryName: String?,
                            rows: Set<Key>) -> SessionNeedsYou {
        var byRow: [Key: [Need]] = [:]
        var other: [WaitingList.Row] = []
        let own = primaryName ?? ""

        func place(_ key: Key, _ need: Need, row: @autoclosure () -> WaitingList.Row) {
            if rows.contains(key) { byRow[key, default: []].append(need) } else { other.append(row()) }
        }
        func answerNote(_ mayAnswer: Bool, host: String?) -> String? {
            mayAnswer ? nil : ReasonPhrases.answerOn(host: host)
        }

        for decision in pendingDecisions {
            let note = answerNote(decision.youMayAnswer, host: primaryName)
            let need = Need(id: decision.requestId, kind: .decision(requestId: decision.requestId), host: own,
                            itemRef: decision.requestId, mayAnswer: decision.youMayAnswer, footnote: note)
            place(Key(host: "", tag: decision.tag), need,
                  row: fallbackRow(need, host: own, title: decision.prompt, tag: decision.tag))
        }
        for (host, held) in hostedDecisions.sorted(by: { $0.key < $1.key }) {
            for decision in held {
                let note = answerNote(decision.youMayAnswer, host: host)
                let need = Need(id: decision.requestId, kind: .decision(requestId: decision.requestId), host: host,
                                itemRef: decision.requestId, mayAnswer: decision.youMayAnswer, footnote: note)
                place(Key(host: identity(of: host, primaryName: primaryName), tag: decision.tag), need,
                      row: fallbackRow(need, host: host, title: decision.prompt, tag: decision.tag))
            }
        }
        for (host, tags) in approvalCounts.sorted(by: { $0.key < $1.key }) {
            for (tag, count) in tags.sorted(by: { $0.key < $1.key }) where count > 0 {
                let name = host.isEmpty ? own : host
                let need = Need(id: "approval|\(host)|\(tag)", kind: .approval(count: count), host: name,
                                itemRef: "", mayAnswer: false, footnote: nil)
                place(Key(host: identity(of: host, primaryName: primaryName), tag: tag), need,
                      row: fallbackRow(need, host: name, title: ReasonPhrases.waitingForApproval(count: count), tag: tag))
            }
        }
        return SessionNeedsYou(byRow: byRow.mapValues(ordered), other: other.sorted { $0.id < $1.id })
    }

    // MARK: - Private

    private static func identity(of host: String, primaryName: String?) -> String {
        host.isEmpty || host == primaryName ? "" : host
    }

    private static func ordered(_ needs: [Need]) -> [Need] {
        func rank(_ need: Need) -> Int {
            switch need.kind {
            case .decision: return 0
            case .approval: return 1
            case .ended: return 2
            }
        }
        return needs.enumerated().sorted { a, b in
            rank(a.element) != rank(b.element) ? rank(a.element) < rank(b.element) : a.offset < b.offset
        }.map(\.element)
    }

    private static func fallbackRow(_ need: Need, host: String, title: String, tag: String) -> WaitingList.Row {
        let kind: PushKindWire
        var requestId: String?
        if case .decision(let id) = need.kind { kind = .decision; requestId = id } else { kind = .approval }
        return WaitingList.Row(id: need.id, itemRef: need.itemRef, kind: kind, host: host, agent: nil,
                               title: title.isEmpty ? ReasonPhrases.decisionWaiting : title, since: nil, deadline: nil,
                               requestId: requestId, tag: tag,
                               footnote: need.footnote ?? (need.canAnswerHere ? nil : ReasonPhrases.answerOn(host: host.isEmpty ? nil : host)))
    }
}

#if !os(tvOS)
// Not compiled for tvOS: the Apple TV is read-only (no Secure Enclave key, no push, no state-changing sender).
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
// MARK: - The store's side

extension DaemonStore {
    /// What the Sessions tab says for each row. With a push model (`waiting` and `departed` given) those
    /// are the source; otherwise the store's own lists.
    public func sessionNeedsYou(waiting: [PushWaitingItemWire]?, departed: [PushDepartedItem],
                                rows: Set<SessionNeedsYou.Key>, primaryAddress: String?,
                                now: Date) -> SessionNeedsYou {
        let primary = decisionActions.primaryHostName
        if let waiting {
            return SessionNeedsYou.make(
                waiting: waiting, departed: departed, primaryName: primary, rows: rows,
                display: waitingDisplay(primaryName: primary ?? "", primaryAddress: primaryAddress), now: now)
        }
        return SessionNeedsYou.make(
            pendingDecisions: pendingDecisions, hostedDecisions: hostedDecisions,
            approvalCounts: approvalCounts, primaryName: primary, rows: rows)
    }
}
#endif
