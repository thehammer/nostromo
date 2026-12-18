// NostromoKit — TabBadges.swift
//
// What the phone's Queue tab lists and what its two tab badges count. Pure.
//
// The Queue tab lists jobs, approvals and held decisions; sessions of any Mac are the Sessions
// tab's. The Queue badge is the "Waiting on you" count, equal to the app icon's; the Perri badge is the PRs
// waiting for the operator's review, each counted once however many Macs list it.

import Foundation

public enum TabBadges {

    /// Every row but a session's.
    public static func queueTabRows(_ rows: [MergedQueueRow]) -> [MergedQueueRow] {
        rows.filter { $0.kind != .session }
    }

    /// The Queue tab's badge: "Waiting on you", which is the app icon's badge (the same items, counted by
    /// the primary), not the "Needs you" group of the list below it.
    public static func queue(waiting: [PushWaitingItemWire]) -> Int { waiting.count }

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

    /// What VoiceOver says for the Perri tab: "Perri: 2 pull requests need your review".
    public static func perriLabel(count: Int) -> String {
        switch count {
        case 0:  return "Perri: no pull requests need your review"
        case 1:  return "Perri: 1 pull request needs your review"
        default: return "Perri: \(count) pull requests need your review"
        }
    }

    /// What VoiceOver says for the Queue tab: "Queue: 3 waiting on you". It counts what the app icon counts
    /// (jobs, approvals, decisions and review requests), so it does not say "jobs" or "approvals" only.
    public static func queueLabel(count: Int) -> String { "Queue: \(count) waiting on you" }
}
