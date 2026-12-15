// NostromoKit — TabBadges.swift
//
// What the phone's Queue tab lists and what its two tab badges count. Pure.
//
// The Queue tab lists jobs, approvals and held decisions; sessions of any Mac are the Sessions
// tab's. The Queue badge is the "Waiting on you" count, equal to the app icon's; the Perri badge is the PRs
// waiting for the operator's review, each counted once however many Macs list it.

import Foundation

public enum TabBadges {

    /// The buckets of PRs that wait for the operator (the others wait on the author or on a bot).
    static let reviewBuckets: Set<String> = ["requested", "needs_review"]

    /// Every row but a session's.
    public static func queueTabRows(_ rows: [MergedQueueRow]) -> [MergedQueueRow] {
        rows.filter { $0.kind != .session }
    }

    /// The Queue tab's badge: "Waiting on you", which is the app icon's badge (the same items, counted by
    /// the primary), not the "Needs you" group of the list below it.
    public static func queue(waiting: [PushWaitingItemWire]) -> Int { waiting.count }

    /// PRs in `requested` or `needs_review` across the Macs in scope, once per `repo#number`.
    /// `primaryQueue` is the paired Mac's own queue (`nil` when it is out of scope).
    public static func perri(primaryQueue: [PrQueueItem]?, sections: [PerriHostSection]) -> Int {
        var seen = Set<String>()
        for item in primaryQueue ?? [] where reviewBuckets.contains(item.bucket) {
            seen.insert("\(item.repo)#\(item.number)")
        }
        for section in sections {
            for row in section.rows where reviewBuckets.contains(row.bucket) {
                seen.insert(prKey(of: row))
            }
        }
        return seen.count
    }

    /// `host|repo#number#bucket` -> `repo#number`.
    private static func prKey(of row: HostedPerriRow) -> String {
        var key = row.id
        if key.hasPrefix(row.host + "|") { key.removeFirst(row.host.count + 1) }
        let suffix = "#" + row.bucket
        if key.hasSuffix(suffix) { key.removeLast(suffix.count) }
        return key
    }
}
