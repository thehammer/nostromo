import Combine
import Foundation
import NostromoKit

// The Perri pane's curated queue, as the Mac draws it. The daemon sorts the rows into groups; the
// app never re-groups them. It renders each row's `group` in one fixed order, words it with Kit's
// one wording table (`PerriQueueWording`), and offers the actions that group allows.
//
// Pure: no view, no clock and no zone of its own (callers pass `now` and the zone).

// MARK: - Sections

/// One block of the pane, in the order the pane draws them. Deferred and ignored share one block.
enum PerriQueueSection: String, CaseIterable, Equatable {
    case needsYou, bumpsReady, awaitingAuthor, held, parked, checks

    /// The sections in the order the pane draws them.
    static let order: [PerriQueueSection] = [.needsYou, .bumpsReady, .awaitingAuthor, .held, .parked, .checks]

    /// The section a row goes in. A row with no group (an older daemon) or one this build does not
    /// know needs the operator: it is shown, never put in a collapsed block. The daemon does the same.
    static func of(_ group: QueueGroup?) -> PerriQueueSection {
        switch group {
        case .bumpsReady?:                return .bumpsReady
        case .awaitingAuthor?:            return .awaitingAuthor
        case .held?:                      return .held
        case .deferred?, .ignored?:       return .parked
        case .ciNotReady?:                return .checks
        case .needsYou?, .unknown?, nil:  return .needsYou
        }
    }

    var title: String {
        switch self {
        case .needsYou:       return PerriQueueWording.groupTitle(.needsYou)
        case .bumpsReady:     return PerriQueueWording.groupTitle(.bumpsReady)
        case .awaitingAuthor: return PerriQueueWording.groupTitle(.awaitingAuthor)
        case .held:           return PerriQueueWording.groupTitle(.held)
        case .parked:         return PerriQueueWording.groupTitle(.deferred)
        case .checks:         return PerriQueueWording.groupTitle(.ciNotReady)
        }
    }

    /// Needs you is the list the operator works; every other block is collapsible.
    var isCollapsible: Bool { self != .needsYou }

    /// A row in this block is one the operator can still act on with Defer, Ignore or Hold.
    var allowsParking: Bool { self == .needsYou || self == .bumpsReady }

    /// A row in this block has a state the operator can lift ("Show in Needs you").
    var allowsShowInNeedsYou: Bool { self == .awaitingAuthor || self == .held || self == .parked }

    /// A hidden block's rows carry who set the state and when it comes back.
    var isHidden: Bool { self != .needsYou && self != .bumpsReady }
}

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

// MARK: - Row text

/// What one row says, in words. Built from the daemon's facts; nothing here is a raw wire word.
struct PerriQueueRowText: Equatable {
    let title: String
    let subtitle: String
    let chip: String
    /// "Patch · npm" on a dependabot row.
    let bump: String?
    /// Who parked a hidden row and when it comes back; nil on a row in Needs you or Bumps ready.
    let hiddenLine: String?
    /// The note a person or Perri typed, on a hidden row.
    let note: String?
    /// The whole row for VoiceOver.
    let spoken: String
    let section: PerriQueueSection

    static let unknownGroupChip = "In another group"

    /// The facts as the wording reads them, with the Mac's two rules: an unknown or missing group is
    /// Needs you, and a note the daemon wrote for a rule (the chip in words) is not a typed note.
    static func facts(_ item: PrListItemModel) -> PerriQueueRowFacts {
        var facts = item.queueFacts
        facts.group = PerriQueueSection.group(of: item.group)
        if item.setBy?.kind == .rule { facts.note = "" }
        return facts
    }

    init(_ item: PrListItemModel, now: Date, zone: TimeZone) {
        let facts = Self.facts(item)
        section = PerriQueueSection.of(item.group)
        title = item.title
        subtitle = "\(item.repo) #\(item.number) • \(item.author)"
        chip = item.group == .unknown ? Self.unknownGroupChip : PerriQueueWording.chip(facts, now: now)
        bump = PerriQueueWording.bump(facts)
        if section.isHidden {
            let line = PerriQueueWording.hiddenLine(facts, now: now, zone: zone)
            hiddenLine = line.isEmpty ? nil : line
            note = PerriQueueWording.note(facts)
        } else {
            hiddenLine = nil
            note = nil
        }
        spoken = Self.spoken(item: item, facts: facts, chip: chip, bump: bump, section: section,
                             hiddenLine: hiddenLine, note: note)
    }

    private static func spoken(
        item: PrListItemModel, facts: PerriQueueRowFacts, chip: String, bump: String?,
        section: PerriQueueSection, hiddenLine: String?, note: String?
    ) -> String {
        var first = "Pull request \(item.number), \(item.title), in \(item.repo)"
        if !item.author.isEmpty { first += " by \(item.author)" }
        var parts = [first, chip]
        if let bump { parts.append(bump) }
        switch item.ciState {
        case .success: parts.append("checks passing")
        case .failure: parts.append("checks failing")
        case .pending: parts.append("checks running")
        case .unknown: break
        }
        if let hiddenLine { parts.append(hiddenLine) }
        if let note { parts.append(note) }
        return parts.joined(separator: ". ") + "."
    }
}

extension PerriQueueSection {
    /// The group a row is worded as: its own, or Needs you when it has none this build knows.
    static func group(of group: QueueGroup?) -> QueueGroup {
        switch group {
        case nil, .unknown?: return .needsYou
        case let known?:     return known
        }
    }

    /// What an empty Needs you list says.
    static let emptyNeedsYou = "Nothing needs you"

    /// "Waiting on author, 5 pull requests, collapsed" (or "expanded").
    func spokenHeader(count: Int, open: Bool) -> String {
        "\(title), \(count) \(count == 1 ? "pull request" : "pull requests"), \(open ? "expanded" : "collapsed")"
    }
}

// MARK: - What a row offers

enum PerriQueueActionPolicy {
    /// The actions a row in `section` offers. With the store off (a work Mac) none that writes is
    /// offered; History is a read and a Checks row offers only that.
    static func actions(in section: PerriQueueSection, store: PerriQueueStore) -> [PerriQueueAction] {
        var out: [PerriQueueAction] = []
        if store != .off {
            if section.allowsParking { out += [.deferPR, .ignore, .hold] }
            if section.allowsShowInNeedsYou { out.append(.showInNeedsYou) }
        }
        out.append(.history)
        return out
    }

    /// The write actions only (the hover buttons).
    static func writes(in section: PerriQueueSection, store: PerriQueueStore) -> [PerriQueueAction] {
        actions(in: section, store: store).filter { $0 != .history }
    }

    static let workMacFooter = "This is a work Mac: hidden states live on your main Mac."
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

// MARK: - The reason sheet's fields

/// What the Defer, Ignore and Hold sheet holds, and what it will send.
struct PerriQueueActionDraft: Equatable {
    enum Kind: Equatable { case deferPR, ignore, hold }

    static let reasonLimit = 140
    static let personLimit = 39
    static let defaultUntilDays = 7
    static let maxUntilDays = 30
    static let placeholder = "A short note about the PR (no patient or customer details)"

    let kind: Kind
    private(set) var reason = ""
    /// True once `setReason` has dropped a hidden or unusual character.
    private(set) var reasonWasCleaned = false
    private(set) var person = ""
    /// Defer and Hold: whether a date is set. Defer starts with one (7 days); Hold without.
    var hasUntil: Bool
    var until: Date
    /// Ignore: "Come back when the code changes".
    var comesBackOnNewCode = true

    init(kind: Kind, now: Date, calendar: Calendar) {
        self.kind = kind
        hasUntil = kind == .deferPR
        until = calendar.date(byAdding: .day, value: Self.defaultUntilDays, to: now) ?? now
    }

    // MARK: Fields

    /// Sets the note as the daemon reads it (`src/data/perri_curation/validate.rs`): hidden characters are
    /// dropped (see `isHidden`), and the note is capped at 140 Unicode scalars, not graphemes.
    mutating func setReason(_ raw: String) {
        let kept = raw.unicodeScalars.filter { !Self.isHidden($0) }
        if kept.count != raw.unicodeScalars.count { reasonWasCleaned = true }
        var scalars = String.UnicodeScalarView()
        scalars.append(contentsOf: kept.prefix(Self.reasonLimit))
        reason = String(scalars)
    }

    /// What the daemon refuses in a note: `c.is_control() || is_hidden_char(c)`. That is every control
    /// character (line breaks and tabs), `is_invisible` (`src/data/work/untrusted.rs`: format characters,
    /// soft hyphen, variation selectors, the tag block, blank fillers) and the unusual spaces
    /// (`is_unusual_space`, `src/approvals/display.rs`).
    static func isHidden(_ s: Unicode.Scalar) -> Bool {
        switch s.value {
        case 0x00AD, 0x034F, 0x0600...0x0605, 0x061C, 0x06DD, 0x070F, 0x0890...0x0891, 0x08E2, 0x115F, 0x1160,
             0x17B4...0x17B5, 0x180B...0x180F, 0x200B...0x200F, 0x2028, 0x2029, 0x202A...0x202E,
             0x2060...0x206F, 0x2800, 0x3164, 0xFE00...0xFE0F, 0xFEFF, 0xFFA0, 0xFFF0...0xFFFB,
             0x110BD, 0x110CD, 0x13430...0x1343F, 0x1BCA0...0x1BCA3, 0x1D173...0x1D17A, 0xE0000...0xE0FFF:
            return true
        // Unusual spaces: no-break, Ogham, en/em/thin, narrow no-break, medium mathematical, ideographic.
        case 0x00A0, 0x1680, 0x2000...0x200A, 0x202F, 0x205F, 0x3000:
            return true
        default:
            return s.properties.generalCategory == .control
        }
    }

    /// Sets the person: only letters, digits and hyphens, at most 39, a leading `@` dropped.
    mutating func setPerson(_ raw: String) {
        let name = raw.hasPrefix("@") ? String(raw.dropFirst()) : raw
        person = String(name.filter { Self.isPersonCharacter($0) }.prefix(Self.personLimit))
    }

    private static func isPersonCharacter(_ c: Character) -> Bool {
        c.isASCII && (c.isLetter || c.isNumber || c == "-")
    }

    /// "23/140".
    var counter: String { "\(reason.unicodeScalars.count)/\(Self.reasonLimit)" }

    /// Shown under the note when text was cleaned up.
    static let cleanedNotice = "Some invisible or unusual characters were removed"

    /// The daemon needs a note, and 1 to 140 characters of it.
    var canSubmit: Bool {
        !reason.trimmingCharacters(in: .whitespaces).isEmpty && reason.unicodeScalars.count <= Self.reasonLimit
    }

    /// Tomorrow through 30 days from `now`: the daemon refuses a date that is not in the future or is
    /// more than 30 days ahead.
    static func untilRange(now: Date, calendar: Calendar) -> ClosedRange<Date> {
        let start = calendar.startOfDay(for: now)
        let tomorrow = calendar.date(byAdding: .day, value: 1, to: start) ?? now
        let last = calendar.date(byAdding: .day, value: maxUntilDays, to: start) ?? now
        return tomorrow...last
    }

    // MARK: The frame

    /// The one `perri_queue_act` this sheet sends. `until` is the picked day, in the Mac's zone.
    func request(requestId: String, repo: String, number: Int, calendar: Calendar, now: Date) -> ClientPerriQueueAct {
        let verb: PerriQueueVerb = { switch kind { case .deferPR: return .deferPR; case .ignore: return .ignore; case .hold: return .hold } }()
        var msg = ClientPerriQueueAct(requestId: requestId, op: verb, repo: repo, number: number,
                                      reason: reason.trimmingCharacters(in: .whitespaces))
        if kind == .deferPR, !person.isEmpty { msg.deferredTo = person }
        if kind != .ignore, hasUntil {
            let range = Self.untilRange(now: now, calendar: calendar)
            msg.until = Self.dayString(min(max(until, range.lowerBound), range.upperBound), calendar: calendar)
        }
        if kind == .ignore { msg.untilHeadChanges = comesBackOnNewCode }
        return msg
    }

    static func dayString(_ date: Date, calendar: Calendar) -> String {
        let c = calendar.dateComponents([.year, .month, .day], from: date)
        return String(format: "%04d-%02d-%02d", c.year ?? 0, c.month ?? 0, c.day ?? 0)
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
