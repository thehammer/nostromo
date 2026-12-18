import Combine
import Foundation
import NostromoKit

// The Perri pane's curated queue, as the Mac draws it. The daemon sorts the rows into groups; the
// app never re-groups them. It renders each row's `group` in one fixed order, words it with Kit's
// one wording table (`PerriQueueWording`), and offers the actions that group allows.
//
// Pure: no view, no clock and no zone of its own (callers pass `now` and the zone).

// MARK: - Blocks

// `PerriQueueSection` (the order, the block a row goes in, what each block allows) is Kit's, shared with the phone.

/// One drawn block: a section and its rows.
struct PerriQueueBlock: Identifiable, Equatable {
    let section: PerriQueueSection
    let rows: [PrListItemModel]
    var id: PerriQueueSection { section }
}

/// The pane's rows, in sections.
struct PerriQueueLayout: Equatable {
    /// Non-empty sections only, in the pane's fixed order; rows keep the daemon's order.
    let blocks: [PerriQueueBlock]

    init(items: [PrListItemModel]) {
        var buckets: [PerriQueueSection: [PrListItemModel]] = [:]
        for item in items { buckets[PerriQueueSection.of(item.group), default: []].append(item) }
        blocks = PerriQueueSection.order.compactMap { section in
            buckets[section].map { PerriQueueBlock(section: section, rows: $0) }
        }
    }

    func rows(in section: PerriQueueSection) -> [PrListItemModel] {
        blocks.first { $0.section == section }?.rows ?? []
    }
}

// MARK: - Open and closed blocks, per Mac

/// Which collapsible blocks are open, remembered on this Mac (one `UserDefaults` key per block).
/// Every block starts closed.
final class PerriGroupOpenModel: ObservableObject {
    static func key(_ section: PerriQueueSection) -> String { "perriQueue.group.open.\(section.rawValue)" }

    private let defaults: UserDefaults
    @Published private(set) var open: Set<PerriQueueSection>

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        open = Set(PerriQueueSection.order.filter { $0.isCollapsible && defaults.bool(forKey: Self.key($0)) })
    }

    func isOpen(_ section: PerriQueueSection) -> Bool { !section.isCollapsible || open.contains(section) }

    func set(_ section: PerriQueueSection, open isOpen: Bool) {
        guard section.isCollapsible else { return }
        defaults.set(isOpen, forKey: Self.key(section))
        if isOpen { open.insert(section) } else { open.remove(section) }
    }

    func toggle(_ section: PerriQueueSection) { set(section, open: !isOpen(section)) }

    /// "Show all hidden": every collapsible block open.
    func showAllHidden() {
        for section in PerriQueueSection.order { set(section, open: true) }
    }

    /// Whether any block with rows is still closed (so "Show all hidden" has something to do).
    func hasClosed(among sections: [PerriQueueSection]) -> Bool {
        sections.contains { !isOpen($0) }
    }
}

// MARK: - Errors, in words

/// An act's or a history's refusal, in words. No code reaches the screen: a word this build does not
/// know gets the general line.
enum PerriQueueErrorWording {
    static func message(_ code: String, primary: String = "your main Mac") -> String {
        switch code {
        case "primary_unreachable":         return "Couldn't reach \(primary). Try again."
        case "not_on_this_mac":             return "This pull request's notes live on another Mac."
        case "invalid_args":                return "That wasn't accepted. Check the note and try again."
        case "not_found":                   return "That pull request is no longer in the queue."
        case "no_effect_on_checks":         return "Its checks aren't ready, so this changes nothing."
        case "head_unknown":                return "Perri doesn't have this pull request's latest commit yet. Try again in a minute."
        case "not_saved":                   return "Couldn't save that. Try again."
        case "perri_off":                   return "Perri is turned off."
        case "not_permitted":               return "This app isn't allowed to change the queue."
        case "requires_secure_connection":  return "Changing the queue needs a secure connection."
        case "unidentified_caller":         return "Nostromo couldn't tell who was asking. Try again."
        case "not_supported":               return "This version of Nostromo can't do that yet."
        case "not_sent":                    return "Not connected to Nostromo. Try again."
        case "no_answer":                   return "Nostromo didn't answer. Try again."
        default:                            return "Something went wrong. Try again."
        }
    }

    /// Every code this build words by name.
    static let knownCodes = [
        "primary_unreachable", "not_on_this_mac", "invalid_args", "not_found", "no_effect_on_checks",
        "head_unknown", "not_saved", "perri_off", "not_permitted", "requires_secure_connection",
        "unidentified_caller", "not_supported", "not_sent", "no_answer",
    ]
}

// MARK: - History, in words

enum PerriQueueHistoryWording {
    /// One entry: "Held by Perri · Mon 3:10 pm · Waiting on the vendor fix", "Came back: review
    /// requested again · Tue 3:10 am". `now` and `zone` are the caller's.
    static func line(_ entry: PerriQueueHistoryEntry, now: Date, zone: TimeZone) -> String {
        var parts = [headline(entry)]
        if let ts = entry.ts { parts.append(time(ts, now: now, zone: zone)) }
        if let reason = entry.reason, !reason.isEmpty { parts.append(reason) }
        return parts.joined(separator: " · ")
    }

    private static func headline(_ entry: PerriQueueHistoryEntry) -> String {
        switch entry.event {
        case .set, .changed:
            let what = stateWord(entry)
            let prefix = entry.event == .changed ? "Changed to \(what.lowercased())" : what
            return prefix + " by " + who(entry.setBy)
        case .unhidden:
            return "Shown in Needs you by " + who(entry.setBy)
        case .resurfaced:
            return "Came back: " + cause(entry.cause)
        case .expired:
            return "Came back: its date passed"
        case .retired:
            return "Cleared: " + cause(entry.cause)
        case .imported:
            return "Imported from Perri's notes"
        case .importedSkipped:
            let n = entry.count.map { $0 > 1 ? "\($0) lines" : "A line" } ?? "A line"
            return "\(n) from Perri's notes skipped: " + cause(entry.cause)
        case .unknown:
            return "Something changed"
        }
    }

    private static func stateWord(_ entry: PerriQueueHistoryEntry) -> String {
        switch entry.state {
        case .deferred?:
            if let to = entry.deferredTo, !to.isEmpty { return "Deferred to \(to)" }
            return "Deferred"
        case .ignored?:     return "Ignored"
        case .held?:        return "Held"
        case .shownByHand?: return "Shown"
        case .unknown?, nil: return "Marked"
        }
    }

    private static func who(_ setBy: PerriSetBy?) -> String {
        switch setBy?.kind {
        case .operator?:
            let label = setBy?.label ?? ""
            return label.isEmpty ? "you" : "you on \(label)"
        case .perri?:    return "Perri"
        case .rule?:     return "a rule"
        case .import?:   return "the import"
        case .unknown?, nil: return "someone"
        }
    }

    private static func cause(_ cause: PerriAuditCause?) -> String {
        switch cause {
        case .newHead?:       return "new commit"
        case .rerequested?:   return "review requested again"
        case .mentionedYou?:  return "you were mentioned"
        case .until?:         return "its date passed"
        case .targetVersion?: return "the bump's version changed"
        case .closed?:        return "the pull request was closed"
        case .merged?:        return "the pull request was merged"
        case .capacity?:      return "the list was full"
        case .outOfDate?:     return "the note was out of date"
        case .unreadable?:    return "the line could not be read"
        case .malformed?:     return "the line was not understood"
        case .overLimit?:     return "the note was too long"
        case .clockAhead?:    return "its date was too far ahead"
        case .existing?:      return "it already had a note"
        case .unknown?, nil:  return "something changed"
        }
    }

    /// "Mon 3:10 pm" within the week, "22 Dec 3:10 pm" beyond it, in `zone`.
    static func time(_ date: Date, now: Date, zone: TimeZone) -> String {
        let recent = now.timeIntervalSince(date) < 7 * 24 * 3600
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX")
        f.timeZone = zone
        f.dateFormat = recent ? "EEE h:mm a" : "d MMM h:mm a"
        return f.string(from: date).replacingOccurrences(of: "AM", with: "am").replacingOccurrences(of: "PM", with: "pm")
    }
}

// MARK: - The reason sheet's frame

extension PerriQueueActionDraft {
    /// The one `perri_queue_act` this sheet sends. `until` is the picked day, in the Mac's zone.
    func request(requestId: String, repo: String, number: Int, calendar: Calendar, now: Date) -> ClientPerriQueueAct {
        let change: PerriQueueActRequest = request(repo: repo, number: number, calendar: calendar, now: now)
        var msg = ClientPerriQueueAct(requestId: requestId, op: change.op, repo: repo, number: number,
                                      reason: change.reason)
        msg.deferredTo = change.deferredTo
        msg.until = change.until
        msg.resurfaceOnNewHead = change.flags.resurfaceOnNewHead
        msg.untilHeadChanges = change.flags.untilHeadChanges
        return msg
    }
}

// MARK: - The import notice

/// "Imported N holds from Perri's notes.", shown once per Mac (the daemon keeps the notice for a day;
/// this Mac remembers it showed it).
enum PerriImportNoticePolicy {
    static let defaultsKey = "perriQueue.importNoticeShown"

    static func text(_ notice: PerriImportNotice) -> String {
        "Imported \(notice.imported) \(notice.imported == 1 ? "hold" : "holds") from Perri's notes."
    }

    /// The notice this Mac has not shown yet, in words; nil when there is none or it was shown.
    static func pending(_ notice: PerriImportNotice?, defaults: UserDefaults) -> String? {
        guard let notice, notice.imported > 0, defaults.string(forKey: defaultsKey) != stamp(notice) else { return nil }
        return text(notice)
    }

    static func markShown(_ notice: PerriImportNotice, defaults: UserDefaults) {
        defaults.set(stamp(notice), forKey: defaultsKey)
    }

    private static func stamp(_ notice: PerriImportNotice) -> String {
        "\(notice.at.map { Int($0.timeIntervalSince1970) } ?? 0):\(notice.imported)"
    }
}
