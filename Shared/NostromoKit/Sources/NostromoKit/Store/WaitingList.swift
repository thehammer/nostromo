// NostromoKit — WaitingList.swift
//
// "Waiting on you": the list that heads the Queue tab (filtered by `home`, it also feeds the Sessions rows). Pure. The primary's `push_waiting` is the source
// of truth for what is on it and how many (`PushModel.waiting`), so the row count is the badge's by
// construction: the primary computes both from one set. The store only lends display text (a decision's
// prompt, an approval's focus label); a row whose text has not arrived yet still shows its kind and host.
//
//   - "You can answer here": items this device may answer (`may_answer`): decisions and approvals.
//   - "Needs your Mac": everything else the badge counts.
//   - "Just answered": items that left the list in the last 10 minutes, with how they ended. Nothing here
//     depends on which notifications are delivered, only on what the primary and the hosts said.
//
// The clock is injected; nothing reads the wall-clock hour.

import Foundation

/// An item that left `push_waiting` (or that a tapped notification named after it had), and how it ended
/// when the primary said so (`push_detail.ended`).
public struct PushDepartedItem: Equatable, Sendable {
    public let item: PushWaitingItemWire
    public let at: Date
    public let ended: PushEndedWire?

    public init(item: PushWaitingItemWire, at: Date, ended: PushEndedWire? = nil) {
        self.item = item
        self.at = at
        self.ended = ended
    }
}

public struct WaitingList: Equatable {

    /// How long "Just answered" keeps an item.
    public static let endedRetention: TimeInterval = 10 * 60

    public struct Row: Identifiable, Equatable {
        public let id: String
        public let itemRef: String
        public let kind: PushKindWire
        public let host: String
        /// The agent that asks, when the primary says.
        public let agent: String?
        /// The row's main line: the question or label when known, else the kind (and reference).
        public let title: String
        public let since: Date?
        public let deadline: Date?
        public let requestId: String?
        public let tag: String?
        /// `Answer it on tokyo` for a row that stays on its Mac; `nil` for one answered here.
        public let footnote: String?

        /// What a tap on an "answer here" row opens. A decision whose request id has not arrived has no card
        /// to open, so it opens nothing (the list is already on screen); it is never taken for an approval.
        public enum Target: Equatable, Sendable {
            case decision(host: String, requestId: String)
            case approval
            case nothing
        }

        public var target: Target {
            switch kind {
            case .decision: return requestId.map { .decision(host: host, requestId: $0) } ?? .nothing
            case .approval: return .approval
            case .mother, .review: return .nothing
            }
        }

        /// `5 min ago`; `nil` when the primary sent no start time.
        public func age(now: Date) -> String? {
            since.map { WaitingList.ageText(since: $0, now: now) }
        }

        /// `3 min left`; `nil` when the item has no deadline.
        public func timeLeft(now: Date) -> String? {
            deadline.map { WaitingList.timeLeftText(deadline: $0, now: now) }
        }
    }

    public struct Ended: Identifiable, Equatable {
        public let id: String
        public let itemRef: String
        public let kind: PushKindWire
        public let host: String
        /// The focus tag the item named (a decision's or an approval's session), when it did.
        public let tag: String?
        public let title: String
        /// `Answered on tokyo`, `Answered from Ada's iPad`, `Timed out`, `Cancelled`, `Ended on sendai`.
        public let how: String
        public let at: Date
    }

    /// What the store knows about an item, for display only.
    public struct Display {
        public var decisionPrompt: (_ host: String, _ requestId: String) -> String?
        public var approvalLabel: (_ host: String, _ tag: String) -> String?
        /// How a decision ended as its host said it (`decision_resolved`), by request id.
        public var decisionEnding: (_ requestId: String) -> DecisionEndingRecord?
        /// The paired primary's address, so its own name reads "your Mac".
        public var primaryAddress: String?

        public init(decisionPrompt: @escaping (String, String) -> String? = { _, _ in nil },
                    approvalLabel: @escaping (String, String) -> String? = { _, _ in nil },
                    decisionEnding: @escaping (String) -> DecisionEndingRecord? = { _ in nil },
                    primaryAddress: String? = nil) {
            self.decisionPrompt = decisionPrompt
            self.approvalLabel = approvalLabel
            self.decisionEnding = decisionEnding
            self.primaryAddress = primaryAddress
        }
    }

    /// Is anything in `home` waiting or recently gone? For an empty state.
    public static func hasContent(home: TabBadges.Home, waiting: [PushWaitingItemWire],
                                  departed: [PushDepartedItem]) -> Bool {
        waiting.contains { TabBadges.home(of: $0) == home } || departed.contains { TabBadges.home(of: $0.item) == home }
    }

    /// Does the "Waiting on you" section have anything to draw at `now`? Unlike the clockless form, an ended item
    /// past `endedRetention` does not count, so the section emits nothing (no blank card) once the last one expires.
    public static func hasContent(home: TabBadges.Home, waiting: [PushWaitingItemWire],
                                  departed: [PushDepartedItem], now: Date) -> Bool {
        !make(waiting: waiting, departed: departed, home: home, now: now).isEmpty
    }

    public let answerHere: [Row]
    public let needsMac: [Row]
    public let ended: [Ended]

    /// Every item the badge counts.
    public var count: Int { answerHere.count + needsMac.count }
    public var isEmpty: Bool { count == 0 && ended.isEmpty }

    /// The banner on the other tabs: shown only while something waits.
    public var bannerText: String? { WaitingList.bannerText(count: count) }

    public static func make(waiting: [PushWaitingItemWire], departed: [PushDepartedItem],
                            display: Display = Display(), home: TabBadges.Home? = nil, now: Date) -> WaitingList {
        let waiting = waiting.filter { home == nil || TabBadges.home(of: $0) == home }
        let departed = departed.filter { home == nil || TabBadges.home(of: $0.item) == home }
        let rows: [Row] = waiting.map { row(for: $0, display: display) }.sorted(by: newestFirst)
        let live = Set(waiting.map(\.itemRef))
        var entries: [Ended] = []
        for gone in departed where !live.contains(gone.item.itemRef) {
            let entry = ended(for: gone, display: display)
            if now.timeIntervalSince(entry.at) < endedRetention { entries.append(entry) }
        }
        entries.sort { (a: Ended, b: Ended) -> Bool in a.at != b.at ? a.at > b.at : a.id < b.id }
        var seen = Set<String>()
        let ended = entries.filter { seen.insert($0.id).inserted }
        return WaitingList(answerHere: rows.filter { $0.footnote == nil },
                           needsMac: rows.filter { $0.footnote != nil }, ended: ended)
    }

    public static func bannerText(count: Int) -> String? {
        count > 0 ? "\(count) waiting on you" : nil
    }

    public static func ageText(since: Date, now: Date) -> String {
        let s = max(0, now.timeIntervalSince(since))
        if s < 60 { return "just now" }
        if s < 3600 { return "\(Int(s / 60)) min ago" }
        if s < 86_400 { return "\(Int(s / 3600)) h ago" }
        return "\(Int(s / 86_400)) d ago"
    }

    public static func timeLeftText(deadline: Date, now: Date) -> String {
        let s = deadline.timeIntervalSince(now)
        if s <= 0 { return "Timing out" }
        if s < 60 { return "under 1 min left" }
        if s < 3600 { return "\(Int(s / 60)) min left" }
        return "\(Int(s / 3600)) h left"
    }

    // MARK: - Private

    private static func newestFirst(_ a: Row, _ b: Row) -> Bool {
        switch (a.since, b.since) {
        case let (x?, y?) where x != y: return x > y
        case (_?, nil): return true
        case (nil, _?): return false
        default: return a.id < b.id
        }
    }

    private static func kindWord(_ item: PushWaitingItemWire) -> String {
        if item.isGeneric { return "Needs your Mac" }
        switch item.kind {
        case .mother: return "Mother job"
        case .decision: return "Decision"
        case .review: return "Review"
        case .approval: return "Approval"
        }
    }

    private static func title(for item: PushWaitingItemWire, display: Display) -> String {
        switch item.kind {
        case .decision:
            if let id = item.requestId, let prompt = display.decisionPrompt(item.host, id), !prompt.isEmpty { return prompt }
        case .approval:
            if let tag = item.tag, let label = display.approvalLabel(item.host, tag), !label.isEmpty { return label }
        case .mother, .review:
            break
        }
        return item.ref ?? kindWord(item)
    }

    private static func row(for item: PushWaitingItemWire, display: Display) -> Row {
        let answerHere = !item.isGeneric && item.mayAnswer && (item.kind == .decision || item.kind == .approval)
        let footnote: String?
        if answerHere {
            footnote = nil
        } else if item.kind == .review && !item.isGeneric {
            footnote = "Review it in the Reviews tab"
        } else {
            footnote = ReasonPhrases.answerOn(host: item.host, primaryAddress: display.primaryAddress)
        }
        return Row(id: item.id, itemRef: item.itemRef, kind: item.kind, host: item.host, agent: item.agentClass,
                   title: title(for: item, display: display), since: item.since, deadline: item.deadline,
                   requestId: item.requestId, tag: item.tag, footnote: footnote)
    }

    private static func ended(for gone: PushDepartedItem, display: Display) -> Ended {
        let item = gone.item
        var at = gone.at
        let how: String
        if let id = item.requestId, let record = display.decisionEnding(id) {
            at = record.at
            how = line(for: record, host: item.host)
        } else if let wire = gone.ended {
            at = wire.at
            how = line(for: wire, host: item.host)
        } else {
            how = item.kind == .approval ? "Ended on \(name(item.host) ?? "your Mac")" : "No longer waiting"
        }
        return Ended(id: item.itemRef, itemRef: item.itemRef, kind: item.kind, host: item.host,
                     tag: item.tag, title: title(for: item, display: display), how: how, at: at)
    }

    /// A host or device name as a sentence carries it (`ReasonPhrases.hostText`): control and bidi characters
    /// dropped, forced left to right; `nil` for none, an empty one or an over-long one.
    private static func name(_ raw: String?) -> String? { ReasonPhrases.hostText(raw) }

    private static func answered(device: String?, place: String, verb: String) -> String {
        if let device = name(device) { return "\(verb) from \(device)" }
        return "\(verb) on \(name(place) ?? "your Mac")"
    }

    private static func line(for record: DecisionEndingRecord, host: String) -> String {
        switch record.kind {
        case .answered(let device): return answered(device: device, place: host, verb: "Answered")
        case .dismissed(let device): return answered(device: device, place: host, verb: "Dismissed")
        case .timedOut: return "Timed out"
        case .cancelled: return "Cancelled"
        }
    }

    /// The words for how an item ended, as the Waiting on you list says them ("Answered from <device>",
    /// "Timed out", ...). The Deny screen uses the same ones.
    public static func endingLine(for wire: PushEndedWire, host: String) -> String { line(for: wire, host: host) }

    private static func line(for wire: PushEndedWire, host: String) -> String {
        let place = wire.byHost ?? host
        switch wire.how {
        case .answered: return answered(device: wire.byDevice, place: place, verb: "Answered")
        case .dismissed: return answered(device: wire.byDevice, place: place, verb: "Dismissed")
        case .timedOut: return "Timed out"
        case .cancelled: return "Cancelled"
        case .ended: return "Ended on \(name(place) ?? "your Mac")"
        }
    }
}

#if !os(tvOS)
// Not compiled for tvOS: the Apple TV is read-only (no Secure Enclave key, no push, no state-changing sender).
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
// MARK: - The store's display text

extension DaemonStore {
    /// What the store knows to put under an item's kind and host: a decision's prompt (or one that just
    /// ended), an approval's focus label, how a decision ended. `primaryName` is the merged queue's label.
    public func waitingDisplay(primaryName: String, primaryAddress: String?) -> WaitingList.Display {
        let approvals = mergedQueue(primaryName: primaryName).filter { $0.kind == .approval }
        let own = decisionActions.primaryHostName
        return WaitingList.Display(
            decisionPrompt: { [self] host, requestId in decisionCard(host: host, requestId: requestId)?.prompt },
            approvalLabel: { host, tag in
                approvals.first { $0.tag == tag && ($0.host ?? own) == host }?.text
            },
            decisionEnding: { [self] requestId in decisionEndings[requestId] },
            primaryAddress: primaryAddress)
    }
}
#endif
