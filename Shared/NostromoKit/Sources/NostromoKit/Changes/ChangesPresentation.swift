// NostromoKit — ChangesPresentation.swift
//
// What the Changes tab on an iPhone or iPad says, as pure functions of what the Macs sent, a clock and a
// time zone. Groups, row words, badges and the merge reason are the Mac overview's
// (`AuthoredPrsPresentation`). This file adds only what a phone has to say: which Mac, how old, what is
// not shown and why. Nothing here sends anything, and nothing on a row can act on a PR.

import Foundation

/// A "look" this phone asked for, until the Macs' checks move or it times out.
public struct ChangesLook: Equatable, Sendable {
    public var startedAt: Date
    /// Mac name to when it had last checked as the look began.
    public var baseline: [String: Date]

    public init(startedAt: Date, baseline: [String: Date] = [:]) {
        self.startedAt = startedAt
        self.baseline = baseline
    }
}

/// The session a row's owner names, on its own Mac.
public struct ChangesOwnerTarget: Equatable, Sendable {
    /// nil is the paired Mac.
    public var host: String?
    public var tag: String
    public var name: String

    public init(host: String?, tag: String, name: String) {
        self.host = host
        self.tag = tag
        self.name = name
    }
}

public struct ChangesRowModel: Equatable, Sendable, Identifiable {
    public var id: String
    /// The Mac overview's row, with no button.
    public var row: AuthoredPrRowModel
    /// The PR on GitHub; nil when the row's link is not exactly that.
    public var url: URL?
    public var queueText: String?
    public var lastKnownText: String?
    public var ownerText: String
    public var ownerTarget: ChangesOwnerTarget?
    /// The whole row as one sentence for VoiceOver.
    public var accessibilityLabel: String
}

public struct ChangesGroupModel: Equatable, Sendable, Identifiable {
    public var group: AuthoredPrGroup
    public var title: String
    public var countText: String
    public var accessibilityLabel: String
    public var rows: [ChangesRowModel]
    public var id: AuthoredPrGroup { group }
}

/// Why there are no rows.
public enum ChangesEmpty: Equatable, Sendable {
    case noOpenPrs
    case notConnected
    case needsUpdate(String)
    case staysOnHost([String])
    case listOff([String])
    case signInMissing(String)
    case notChecked(String)

    public var message: String {
        switch self {
        case .noOpenPrs: return "No open PRs"
        case .notConnected: return "Not connected to your Mac"
        case .needsUpdate(let name): return ChangesWords.needsUpdate(name)
        case .staysOnHost(let names): return ChangesWords.staysOnHost(names.joined(separator: ", "))
        case .listOff(let names): return ChangesWords.listOff(names.joined(separator: ", "))
        case .signInMissing(let name): return ChangesWords.signIn(name)
        case .notChecked(let name): return ChangesWords.notChecked(name)
        }
    }
}

/// Lines said both as a note and as an empty state.
private enum ChangesWords {
    static func needsUpdate(_ name: String) -> String { "\(name) needs updating to show PRs here" }
    static func staysOnHost(_ names: String) -> String { "PRs on \(names) stay there" }
    static func listOff(_ names: String) -> String { "The PR list is off on \(names)" }
    static func signIn(_ name: String) -> String { "Sign in to GitHub on \(name) to see its PRs" }
    static func notChecked(_ name: String) -> String { "\(name) has not checked yet" }
}

public struct ChangesScreenModel: Equatable, Sendable {
    /// `Checked 40 s ago`, or `Checking…` while a look is in flight.
    public var checkedLine: String?
    /// One line per Mac for what is not shown, and why.
    public var notes: [String]
    public var groups: [ChangesGroupModel]
    public var empty: ChangesEmpty?
}

public enum ChangesPresentation {

    private typealias P = AuthoredPrsPresentation

    /// How long a look may be shown as in flight.
    static let lookWindow: TimeInterval = 30
    /// A list checked within this of a look is not checked again for it (`docs/authored-prs.md`).
    static let lookGap: TimeInterval = 15
    /// A last-known time older than this is said as an age: a clock time would not say which day.
    static let clockTimeLimit: TimeInterval = 12 * 3600

    public static func screen(sources: [ChangesSource], linkLive: Bool, primarySupported: Bool,
                              look: ChangesLook?, now: Date, timeZone: TimeZone) -> ChangesScreenModel {
        let sources = linkLive ? sources : sources.map { source in
            var away = source
            away.connected = false
            return away
        }
        let joined = ChangesJoin.rows(sources).filter { !P.isExpired($0.pr, now: now) }
        let groups = groupModels(joined, now: now, timeZone: timeZone)
        let empty = groups.isEmpty
            ? emptyState(sources, linkLive: linkLive, primarySupported: primarySupported) : nil
        var notes = sources.flatMap {
            Self.notes($0, oldPrimary: linkLive && !primarySupported, timeZone: timeZone)
        }
        // The empty state already says it.
        switch empty {
        case .staysOnHost(let names)?:
            let said = Set(names.map(ChangesWords.staysOnHost))
            notes.removeAll { said.contains($0) }
        case .listOff(let names)?:
            let said = Set(names.map(ChangesWords.listOff))
            notes.removeAll { said.contains($0) }
        case let other?:
            notes.removeAll { $0 == other.message }
        case nil:
            break
        }
        let checking = look.map {
            isInFlight($0, sources: sources, primarySupported: primarySupported, now: now)
        } ?? false
        return ChangesScreenModel(
            checkedLine: checking ? "Checking…" : checkedLine(sources, now: now),
            notes: notes, groups: groups, empty: empty)
    }

    // MARK: Rows

    private static func groupModels(_ joined: [ChangesJoinedRow], now: Date, timeZone: TimeZone) -> [ChangesGroupModel] {
        let byId = Dictionary(joined.map { ($0.pr.id, $0) }, uniquingKeysWith: { first, _ in first })
        let groups = P.groups(joined.map(\.pr), showAll: Set(AuthoredPrGroup.displayOrder), now: now,
                              timeZone: timeZone, perri: true, merge: true, mergeQueue: true, markHandled: true)
        return groups.map { group in
            ChangesGroupModel(
                group: group.group, title: group.title, countText: group.countText,
                accessibilityLabel: group.accessibilityLabel,
                rows: group.rows.compactMap { row in
                    byId[row.id].map { model(row, $0, now: now, timeZone: timeZone) }
                })
        }
    }

    private static func model(_ shared: AuthoredPrRowModel, _ joined: ChangesJoinedRow,
                              now: Date, timeZone: TimeZone) -> ChangesRowModel {
        var row = shared
        // The Mac's merge reason stays in the review line; there is nothing to press here.
        row.mergeButton = nil
        if joined.ownedHidden {
            let words = "In a session on \(joined.ownerHostName)"
            row.ownerPrefix = words
            row.ownerJobId = nil
            row.ownerSuffix = ""
            // The shared rules do not know this kind of owner and say it is unknown.
            if let range = row.accessibilityLabel.range(of: ", owner unknown", options: .backwards) {
                row.accessibilityLabel.replaceSubrange(range, with: ", in a session on \(joined.ownerHostName)")
            }
        }
        let pr = joined.pr
        let queueText = P.queueWords(pr)
        let lastKnown = lastKnownText(joined, now: now, timeZone: timeZone)
        return ChangesRowModel(
            id: row.id, row: row,
            url: AuthoredPrsLinks.pullRequestURL(pr.url, repo: pr.repo, number: pr.number),
            queueText: queueText, lastKnownText: lastKnown, ownerText: row.ownerText,
            ownerTarget: ownerTarget(joined),
            accessibilityLabel: [row.accessibilityLabel, queueText, lastKnown].compactMap { $0 }
                .joined(separator: ", "))
    }

    private static func ownerTarget(_ joined: ChangesJoinedRow) -> ChangesOwnerTarget? {
        let owner = joined.pr.owner
        guard owner.kind != .ambiguous, let tag = owner.tag, !tag.isEmpty,
              !isBuiltInFocus(tag: tag, agentName: "") else { return nil }
        let name = owner.name ?? ""
        return ChangesOwnerTarget(host: joined.ownerHost, tag: tag, name: name.isEmpty ? tag : name)
    }

    private static func lastKnownText(_ joined: ChangesJoinedRow, now: Date, timeZone: TimeZone) -> String? {
        guard joined.isLastKnown else { return nil }
        guard let at = joined.checkedAt else { return "Last known" }
        let when = now.timeIntervalSince(at) < clockTimeLimit
            ? P.clock(at, timeZone: timeZone) : "\(P.age(from: at, now: now)) ago"
        return "Last known · checked \(when)"
    }

    // MARK: What is not shown

    private static func notes(_ source: ChangesSource, oldPrimary: Bool, timeZone: TimeZone) -> [String] {
        let name = source.name
        let paired = source.routeHost == nil
        if source.staysOnHost { return [ChangesWords.staysOnHost(name)] }
        // Nothing can come through a paired Mac that predates the list: only it is told to update.
        if oldPrimary { return paired ? [ChangesWords.needsUpdate(name)] : [] }
        guard let state = source.state else {
            guard source.connected else { return [] }
            return [paired ? ChangesWords.notChecked(name) : ChangesWords.needsUpdate(name)]
        }
        switch state.gate {
        case .off: return source.connected ? [ChangesWords.listOff(name)] : []
        case .unknown: return source.connected ? [ChangesWords.needsUpdate(name)] : []
        case .staysOnHost, .open: break
        }
        var notes: [String] = []
        if source.connected {
            if state.token == .missing { notes.append(ChangesWords.signIn(name)) }
            switch state.poll?.state {
            case .rateLimited?:
                let resumes = state.poll?.until.map { ", resumes \(P.clock($0, timeZone: timeZone))" } ?? ""
                notes.append("\(name): GitHub rate limit low" + resumes)
            case .failing?:
                notes.append("\(name) couldn't reach GitHub")
            default:
                if state.token != .missing && state.checkedAt == nil { notes.append(ChangesWords.notChecked(name)) }
            }
        }
        if state.withheldCount > 0 { notes.append("\(state.withheldCount) more on \(name)") }
        if state.truncated { notes.append("\(name) has more PRs than it sent") }
        return notes
    }

    /// `No open PRs` only when every connected Mac that takes part has checked. nil when a Mac withheld
    /// some: its note says so, and "no open PRs" would not be true.
    private static func emptyState(_ sources: [ChangesSource], linkLive: Bool,
                                   primarySupported: Bool) -> ChangesEmpty? {
        guard linkLive else { return .notConnected }
        guard primarySupported else { return .needsUpdate(ChangesSource.pairedName) }
        let taking = sources.filter { $0.connected && !$0.staysOnHost && $0.state?.gate != .off }
        if taking.isEmpty {
            let stays = sources.filter(\.staysOnHost).map(\.name).sorted()
            if !stays.isEmpty { return .staysOnHost(stays) }
            let off = sources.filter { $0.connected && $0.state?.gate == .off }.map(\.name).sorted()
            return off.isEmpty ? .notConnected : .listOff(off)
        }
        if let source = taking.first(where: { $0.state?.token == .missing }) {
            return .signInMissing(source.name)
        }
        if let source = taking.first(where: {
            $0.state?.gate == .unknown || ($0.state == nil && $0.routeHost != nil)
        }) {
            return .needsUpdate(source.name)
        }
        if let source = taking.first(where: { $0.state?.checkedAt == nil }) {
            return .notChecked(source.name)
        }
        if taking.contains(where: { ($0.state?.withheldCount ?? 0) > 0 }) { return nil }
        return .noOpenPrs
    }

    // MARK: Times

    /// As old as the oldest connected Mac in the list.
    private static func checkedLine(_ sources: [ChangesSource], now: Date) -> String? {
        let checks = sources.filter(\.connected).compactMap { $0.openState?.checkedAt }
        guard let oldest = checks.min() else { return nil }
        let seconds = max(0, Int(now.timeIntervalSince(oldest)))
        if seconds < 60 { return "Checked \(seconds) s ago" }
        if seconds < 3600 { return "Checked \(seconds / 60) min ago" }
        return "Checked \(seconds / 3600) h ago"
    }

    private static func isInFlight(_ look: ChangesLook, sources: [ChangesSource], primarySupported: Bool,
                                   now: Date) -> Bool {
        guard now.timeIntervalSince(look.startedAt) < lookWindow else { return false }
        return sources.contains { source in
            guard source.connected, !source.staysOnHost else { return false }
            guard let state = source.state else { return source.routeHost == nil && primarySupported }
            guard state.gate == .open, state.token != .missing,
                  state.poll?.state != .rateLimited, state.poll?.state != .failing else { return false }
            guard let checked = state.checkedAt else { return true }
            return checked == (look.baseline[source.name] ?? checked)
                && look.startedAt.timeIntervalSince(checked) > lookGap
        }
    }
}
