// NostromoKit — TabBadges.swift
//
// Which phone tab owns each waiting item, and what the tab badges count. Pure.
//
// The tab principle: the phone has one tab for every interactive session (Sessions) and one static tab
// per Mac surface (Queue = the Mac's Mother focus, Perri, Teri, Fred). Each waiting item has exactly one
// home tab, and that tab's badge counts it. Anything new from the Mac gets a home as a static tab or as a
// session; it never gets a cross-cutting list.
//
// Homes, over the primary's `push_waiting` (`home(of:)`):
//   - Sessions: a session's `.decision` (`ask_decision`) and `.approval` (permission), on the session's row.
//   - Queue: `.mother` items, and generic (unknown-kind) items: a newer daemon's item the app cannot place
//     is Mac work, and its row already reads "Needs your Mac". Mother jobs are the Queue tab's rows.
//   - Perri: `.review` items (PRs from others that need the operator's review).
//
// Invariant: Sessions + `queue(waiting:)` + Perri == `push_waiting.count` == the app icon's badge. Generic is checked
// before `kind` (a generic item's `kind` is a placeholder), so each item counts exactly once.
//
// Perri's decisions (`MergedQueueRow.Kind.perriDecision`) are not push items: nothing notifies of them, so
// neither the icon's badge nor the Perri tab's counts them. They are rows of the Queue tab, and its badge
// adds the ones this phone can post an answer to (`queue(waiting:rows:)`), each once.
//
// Without a push model (legacy transport, push off) the Perri badge falls back to the curated count of
// the **Needs you** group (`perri(primaryQueue:sections:)`).

import Foundation

public enum TabBadges {

    /// The tab that owns a waiting item.
    public enum Home: Equatable, Sendable { case sessions, queue, perri }

    /// An item's one home. Generic first: its `kind` is a placeholder.
    public static func home(of item: PushWaitingItemWire) -> Home {
        if item.isGeneric { return .queue }
        switch item.kind {
        case .decision, .approval: return .sessions
        case .review: return .perri
        case .mother: return .queue
        }
    }

    /// The Queue tab lists Mother jobs and Perri's decisions: no session, held-decision or approval row.
    public static func queueTabRows(_ rows: [MergedQueueRow]) -> [MergedQueueRow] {
        rows.filter { $0.kind == .job || $0.kind == .perriDecision }
    }

    /// The Sessions tab's badge: the decisions and approvals that wait on the operator.
    public static func sessions(waiting: [PushWaitingItemWire]) -> Int { count(waiting, in: .sessions) }

    /// The Queue tab's badge: `.mother` and generic items.
    public static func queue(waiting: [PushWaitingItemWire]) -> Int { count(waiting, in: .queue) }

    /// The Queue tab's badge: those items, and each of Perri's decisions in `rows` that this phone can post.
    public static func queue(waiting: [PushWaitingItemWire], rows: [MergedQueueRow]) -> Int {
        queue(waiting: waiting) + rows.filter { $0.kind == .perriDecision && $0.needsYou }.count
    }

    /// The Perri tab's badge with a push model: the `.review` items. It can exceed the rows in the Perri
    /// tab's **Needs you** group (a held PR still counts).
    public static func perri(waiting: [PushWaitingItemWire]) -> Int { count(waiting, in: .perri) }

    /// The first home with something waiting, in the order Sessions, Queue, Perri; `nil` when none.
    public static func firstHome(waiting: [PushWaitingItemWire]) -> Home? {
        [Home.sessions, .queue, .perri].first { count(waiting, in: $0) > 0 }
    }

    /// The pull requests that need the operator: the distinct `repo#number` the daemon put in **Needs you**,
    /// across the primary's queue and the personal satellites' sections. A bump that is ready, a PR waiting
    /// on its author, held, deferred, ignored or with checks not ready never counts, and neither does a
    /// work satellite's row (its repositories are pseudonymous and its hidden states are not shared).
    /// `primaryQueue` is the paired Mac's own queue (`nil` when it is out of scope).
    public static func perri(primaryQueue: [PrQueueItem]?, sections: [PerriHostSection]) -> Int {
        var seen = Set<String>()
        for item in primaryQueue ?? [] where PerriQueueSection.of(item.group) == .needsYou {
            seen.insert(item.id)
        }
        for section in sections where section.host.egress != .work {
            for row in section.needsYou { seen.insert(row.prKey) }
        }
        return seen.count
    }

    /// What VoiceOver says for the Reviews tab: "Reviews: 2 pull requests need your review".
    public static func perriLabel(count: Int) -> String {
        switch count {
        case 0:  return "Reviews: no pull requests need your review"
        case 1:  return "Reviews: 1 pull request needs your review"
        default: return "Reviews: \(count) pull requests need your review"
        }
    }

    /// What VoiceOver says for the Jobs tab: "Jobs: 3 waiting on you".
    public static func queueLabel(count: Int) -> String { "Jobs: \(count) waiting on you" }

    /// What VoiceOver says for the Sessions tab: "Sessions: 1 needs you".
    public static func sessionsLabel(count: Int) -> String {
        count == 0 ? "Sessions: none need you" : "Sessions: \(count) \(count == 1 ? "needs" : "need") you"
    }

    private static func count(_ waiting: [PushWaitingItemWire], in home: Home) -> Int {
        waiting.filter { self.home(of: $0) == home }.count
    }
}
