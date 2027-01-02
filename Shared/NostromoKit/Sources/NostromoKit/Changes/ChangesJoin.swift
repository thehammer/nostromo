// NostromoKit — ChangesJoin.swift
//
// Several Macs each send their own list; the phone shows one row per PR. Pure: the result depends on
// what the Macs said, never on the order their frames arrived in.
//
// The base row comes from a connected Mac over an away one, then the newest check, then the Mac's name.
// Another Mac can add only what is true of that row: Perri's verdict on the same head, and an owner when
// the base row has none. Group and every other fact stay the base row's, and the merge reason is worked
// out from the joined row by the Mac's own rules (`ChangesPresentation`).

import Foundation

/// One Mac as the phone sees it.
public struct ChangesSource: Equatable, Sendable {
    /// What the paired Mac is called.
    public static let pairedName = "This Mac"

    /// `pairedName` for the paired Mac, else the satellite's name.
    public var name: String
    /// The host a chat on this Mac is opened on: nil for the paired Mac.
    public var routeHost: String?
    public var isWork: Bool
    public var connected: Bool
    /// The last `changes_device_state` this Mac sent.
    public var state: ChangesDeviceState?

    public init(name: String, routeHost: String?, isWork: Bool, connected: Bool, state: ChangesDeviceState?) {
        self.name = name
        self.routeHost = routeHost
        self.isWork = isWork
        self.connected = connected
        self.state = state
    }

    /// Its PRs never leave it, so nothing it sent is shown.
    var staysOnHost: Bool { isWork || state?.gate == .staysOnHost }

    /// The frame whose rows count.
    var openState: ChangesDeviceState? {
        guard !isWork, let state, state.gate == .open else { return nil }
        return state
    }
}

public struct ChangesJoinedRow: Equatable, Sendable {
    /// The base Mac's row, perhaps with another Mac's Perri verdict or owner.
    public var pr: AuthoredPr
    public var ownedHidden: Bool
    /// The Mac the owner came from.
    public var ownerHost: String?
    public var ownerHostName: String
    /// No connected Mac holds this PR.
    public var isLastKnown: Bool
    /// When the base Mac last checked.
    public var checkedAt: Date?
}

public enum ChangesJoin {

    private struct Key: Hashable {
        let repo: String
        let number: Int
        init(_ pr: AuthoredPr) {
            repo = pr.repo.lowercased()
            number = pr.number
        }
    }

    private struct Holding {
        let source: ChangesSource
        let checkedAt: Date?
        let row: ChangesRow
    }

    public static func rows(_ sources: [ChangesSource]) -> [ChangesJoinedRow] {
        let open = sources.sorted { $0.name < $1.name }.compactMap { source in
            source.openState.map { (source: source, state: $0) }
        }
        var holdings: [Key: [Holding]] = [:]
        var order: [Key] = []
        for (source, state) in open {
            for row in state.rows {
                let key = Key(row.pr)
                if holdings[key] == nil { order.append(key) }
                if holdings[key]?.contains(where: { $0.source.name == source.name }) == true { continue }
                holdings[key, default: []].append(Holding(source: source, checkedAt: state.checkedAt, row: row))
            }
        }

        var rows = order.compactMap { key -> ChangesJoinedRow? in
            guard let holders = holdings[key] else { return nil }
            let row = joined(holders)
            if row.isLastKnown && isGone(key, holders: holders, open: open) { return nil }
            return row
        }
        // One Mac's list keeps the order it was sent in. Several are merged in the daemon's order.
        if open.filter({ !$0.state.rows.isEmpty }).count > 1 {
            rows.sort { precedes($0.pr, $1.pr) }
        }
        return rows
    }

    /// nil is the oldest.
    private static func isNewer(_ a: Date?, than b: Date?) -> Bool {
        guard let a else { return false }
        guard let b else { return true }
        return a > b
    }

    private static func ranksBefore(_ a: Holding, _ b: Holding) -> Bool {
        if a.source.connected != b.source.connected { return a.source.connected }
        if a.checkedAt != b.checkedAt { return isNewer(a.checkedAt, than: b.checkedAt) }
        return a.source.name < b.source.name
    }

    private static func joined(_ holders: [Holding]) -> ChangesJoinedRow {
        let ranked = holders.sorted(by: ranksBefore)
        // Whether it is still open comes from the newest check, even an away Mac's.
        var newest = ranked[0]
        for holder in ranked where isNewer(holder.checkedAt, than: newest.checkedAt) { newest = holder }
        let isOpen = newest.row.pr.lifecycle == .open
        let base = ranked.first { ($0.row.pr.lifecycle == .open) == isOpen } ?? newest

        var pr = base.row.pr
        if let head = pr.headShaShort {
            let current = ranked.filter { $0.row.pr.headShaShort == head }
                .compactMap { $0.row.pr.perri }
                .filter(\.forCurrentHead)
            if let verdict = current.max(by: { isNewer($1.at, than: $0.at) }) { pr.perri = verdict }
        }

        var owner = base
        if !hasOwner(base.row) {
            let donor = ranked.first { $0.row.pr.owner.tag?.isEmpty == false }
                ?? ranked.first { hasOwner($0.row) }
            if let donor {
                owner = donor
                pr.owner = donor.row.pr.owner
            }
        }

        return ChangesJoinedRow(
            pr: pr, ownedHidden: owner.row.ownedHidden, ownerHost: owner.source.routeHost,
            ownerHostName: owner.source.name, isLastKnown: !holders.contains { $0.source.connected },
            checkedAt: base.checkedAt)
    }

    private static func hasOwner(_ row: ChangesRow) -> Bool {
        row.ownedHidden || row.pr.owner.kind != .unknown
    }

    /// A PR only away Macs hold is gone when a connected Mac's newer, complete list covers its repo (it
    /// lists another PR there) and does not have it. Without that the phone cannot tell.
    private static func isGone(_ key: Key, holders: [Holding],
                               open: [(source: ChangesSource, state: ChangesDeviceState)]) -> Bool {
        open.contains { source, state in
            source.connected && state.token != .missing && !state.truncated
                && holders.allSatisfy { isNewer(state.checkedAt, than: $0.checkedAt) }
                && state.rows.contains { Key($0.pr).repo == key.repo }
                && !state.rows.contains { Key($0.pr) == key }
        }
    }

    /// The daemon's row order: group, newest first, repo, number.
    private static func precedes(_ a: AuthoredPr, _ b: AuthoredPr) -> Bool {
        func rank(_ pr: AuthoredPr) -> Int { AuthoredPrGroup.displayOrder.firstIndex(of: pr.group) ?? .max }
        if rank(a) != rank(b) { return rank(a) < rank(b) }
        if a.updatedAt != b.updatedAt { return isNewer(a.updatedAt, than: b.updatedAt) }
        if a.repo != b.repo { return a.repo < b.repo }
        return a.number < b.number
    }
}
