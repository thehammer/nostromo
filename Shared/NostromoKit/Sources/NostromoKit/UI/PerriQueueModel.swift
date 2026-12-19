// NostromoKit — PerriQueueModel.swift
//
// The curated Perri queue as a surface draws it, shared by the Mac pane and the phone and iPad tab so
// the rules are written once: the fixed order of the blocks, the block a row goes in (an unknown or
// missing group needs the operator), what a row says in words, what a row offers, and the fields of
// the Defer, Ignore and Hold sheet (the daemon's own note rules). Pure: no view, no clock and no zone
// of its own; callers pass `now` and the zone.

import Foundation

// MARK: - Sections

/// One block of the list, in the order it is drawn. Deferred and ignored share one block.
public enum PerriQueueSection: String, CaseIterable, Equatable {
    case needsYou, bumpsReady, awaitingAuthor, approvedReplies, held, parked, checks

    /// The sections in the order they are drawn.
    public static let order: [PerriQueueSection] = [.needsYou, .bumpsReady, .awaitingAuthor, .approvedReplies, .held, .parked, .checks]

    /// The section a row goes in. A row with no group (an older daemon) or one this build does not
    /// know needs the operator: it is shown, never put in a collapsed block. The daemon does the same.
    public static func of(_ group: QueueGroup?) -> PerriQueueSection {
        switch group {
        case .bumpsReady?:                return .bumpsReady
        case .awaitingAuthor?:            return .awaitingAuthor
        case .approvedReplies?:           return .approvedReplies
        case .held?:                      return .held
        case .deferred?, .ignored?:       return .parked
        case .ciNotReady?:                return .checks
        case .needsYou?, .unknown?, nil:  return .needsYou
        }
    }

    /// The group a row is worded as: its own, or Needs you when it has none this build knows.
    public static func group(of group: QueueGroup?) -> QueueGroup {
        switch group {
        case nil, .unknown?: return .needsYou
        case let known?:     return known
        }
    }

    public var title: String {
        switch self {
        case .needsYou:       return PerriQueueWording.groupTitle(.needsYou)
        case .bumpsReady:     return PerriQueueWording.groupTitle(.bumpsReady)
        case .awaitingAuthor: return PerriQueueWording.groupTitle(.awaitingAuthor)
        case .approvedReplies: return PerriQueueWording.groupTitle(.approvedReplies)
        case .held:           return PerriQueueWording.groupTitle(.held)
        case .parked:         return PerriQueueWording.groupTitle(.deferred)
        case .checks:         return PerriQueueWording.groupTitle(.ciNotReady)
        }
    }

    /// Needs you is the list the operator works; every other block is collapsible.
    public var isCollapsible: Bool { self != .needsYou }

    /// A row in this block is one the operator can still act on with Defer, Ignore or Hold.
    public var allowsParking: Bool { self == .needsYou || self == .bumpsReady || self == .approvedReplies }

    /// A row in this block has a state the operator can lift ("Show in Needs you").
    public var allowsShowInNeedsYou: Bool { self == .awaitingAuthor || self == .held || self == .parked }

    /// A hidden block's rows carry who set the state and when it comes back.
    public var isHidden: Bool { self != .needsYou && self != .bumpsReady }

    /// What an empty Needs you list says.
    public static let emptyNeedsYou = "Nothing needs you"

    /// "Waiting on author, 5 pull requests, collapsed" (or "expanded").
    public func spokenHeader(count: Int, open: Bool) -> String {
        "\(title), \(count) \(count == 1 ? "pull request" : "pull requests"), \(open ? "expanded" : "collapsed")"
    }

    /// "Waiting on author, 5": the heading with its count.
    public func headingWithCount(_ count: Int) -> String { "\(title), \(count)" }
}

// MARK: - Row text

/// What one row says, in words. Built from the daemon's facts; nothing here is a raw wire word.
public struct PerriQueueRowText: Equatable {
    public let title: String
    public let subtitle: String
    public let chip: String
    /// "Patch · npm" on a dependabot row.
    public let bump: String?
    /// Who parked a hidden row and when it comes back; nil on a row in Needs you or Bumps ready.
    public let hiddenLine: String?
    /// The note a person or Perri typed, on a hidden row.
    public let note: String?
    /// The whole row for VoiceOver.
    public let spoken: String
    public let section: PerriQueueSection

    public static let unknownGroupChip = "In another group"

    /// The facts as the wording reads them. The two rules (an unknown or missing group is Needs you; a note
    /// the daemon wrote for a rule is not a typed note) live in `queueFacts`.
    public static func facts(_ item: PrListItemModel) -> PerriQueueRowFacts { item.queueFacts }

    public init(_ item: PrListItemModel, now: Date, zone: TimeZone) {
        self.init(facts: item.queueFacts, now: now, zone: zone)
    }

    public init(_ item: PrQueueItem, now: Date, zone: TimeZone) {
        self.init(facts: item.queueFacts, now: now, zone: zone)
    }

    public init(facts: PerriQueueRowFacts, now: Date, zone: TimeZone) {
        section = PerriQueueSection.of(facts.group)
        title = facts.title
        subtitle = "\(facts.repo) #\(facts.number) • \(facts.author)"
        chip = facts.groupWasUnknown ? Self.unknownGroupChip : PerriQueueWording.chip(facts, now: now)
        bump = PerriQueueWording.bump(facts)
        if section.isHidden {
            let line = PerriQueueWording.hiddenLine(facts, now: now, zone: zone)
            hiddenLine = line.isEmpty ? nil : line
            note = PerriQueueWording.note(facts)
        } else {
            hiddenLine = nil
            note = nil
        }
        var first = "Pull request \(facts.number), \(facts.title), in \(facts.repo)"
        if !facts.author.isEmpty { first += " by \(facts.author)" }
        var parts = [first, chip]
        if let bump { parts.append(bump) }
        switch facts.ciState {
        case .success: parts.append("checks passing")
        case .failure: parts.append("checks failing")
        case .pending: parts.append("checks running")
        case .unknown: break
        }
        if let hiddenLine { parts.append(hiddenLine) }
        if let note { parts.append(note) }
        spoken = parts.joined(separator: ". ") + "."
    }
}

// MARK: - What a row offers

public enum PerriQueueActionPolicy {
    /// The actions a row in `section` offers. With the store off (a work Mac) none that writes is
    /// offered; History is a read and a Checks row offers only that.
    public static func actions(in section: PerriQueueSection, store: PerriQueueStore) -> [PerriQueueAction] {
        var out = writes(in: section, store: store)
        out.append(.history)
        return out
    }

    /// The write actions only.
    public static func writes(in section: PerriQueueSection, store: PerriQueueStore) -> [PerriQueueAction] {
        var out: [PerriQueueAction] = []
        if store != .off {
            if section.allowsParking { out += [.deferPR, .ignore, .hold] }
            if section.allowsShowInNeedsYou { out.append(.showInNeedsYou) }
        }
        return out
    }

    public static let workMacFooter = "This is a work Mac: hidden states live on your main Mac."
}

// MARK: - The reason sheet's fields

/// The change a sheet asks for, before it is signed or sent.
public struct PerriQueueActRequest: Equatable {
    public let op: PerriQueueVerb
    public let repo: String
    public let number: Int
    public var reason: String?
    public var deferredTo: String?
    /// `YYYY-MM-DD`: midnight of that day, in the daemon's zone.
    public var until: String?
    public var flags = PerriQueueFlags()

    public init(op: PerriQueueVerb, repo: String, number: Int, reason: String? = nil, deferredTo: String? = nil,
                until: String? = nil, flags: PerriQueueFlags = PerriQueueFlags()) {
        self.op = op
        self.repo = repo
        self.number = number
        self.reason = reason
        self.deferredTo = deferredTo
        self.until = until
        self.flags = flags
    }
}

/// What the Defer, Ignore and Hold sheet holds, and what it will send. The note follows the daemon's
/// own rules (`src/data/perri_curation/validate.rs`), so what is typed is what is accepted.
public struct PerriQueueActionDraft: Equatable {
    public enum Kind: Equatable { case deferPR, ignore, hold }

    public static let reasonLimit = 140
    public static let personLimit = 39
    public static let defaultUntilDays = 7
    public static let maxUntilDays = 30
    public static let placeholder = "A short note about the PR (no patient or customer details)"

    public let kind: Kind
    public private(set) var reason = ""
    /// True once `setReason` has dropped a hidden or unusual character.
    public private(set) var reasonWasCleaned = false
    public private(set) var person = ""
    /// Defer and Hold: whether a date is set. Defer starts with one (7 days); Hold without.
    public var hasUntil: Bool
    public var until: Date
    /// Ignore: "Come back when the code changes".
    public var comesBackOnNewCode = true

    public init(kind: Kind, now: Date, calendar: Calendar) {
        self.kind = kind
        hasUntil = kind == .deferPR
        until = calendar.date(byAdding: .day, value: Self.defaultUntilDays, to: now) ?? now
    }

    // MARK: Fields

    /// Sets the note as the daemon reads it: hidden characters are dropped (see `isHidden`), and the note is
    /// capped at 140 Unicode scalars, not graphemes. A line break is a control character, so it is dropped.
    public mutating func setReason(_ raw: String) {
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
    public static func isHidden(_ s: Unicode.Scalar) -> Bool {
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
    public mutating func setPerson(_ raw: String) {
        let name = raw.hasPrefix("@") ? String(raw.dropFirst()) : raw
        person = String(name.filter { Self.isPersonCharacter($0) }.prefix(Self.personLimit))
    }

    private static func isPersonCharacter(_ c: Character) -> Bool {
        c.isASCII && (c.isLetter || c.isNumber || c == "-")
    }

    /// "23/140".
    public var counter: String { "\(reason.unicodeScalars.count)/\(Self.reasonLimit)" }

    /// Shown under the note when text was cleaned up.
    public static let cleanedNotice = "Some invisible or unusual characters were removed"

    /// The daemon needs a note, and 1 to 140 characters of it.
    public var canSubmit: Bool {
        !reason.trimmingCharacters(in: .whitespaces).isEmpty && reason.unicodeScalars.count <= Self.reasonLimit
    }

    /// Tomorrow through 30 days from `now`: the daemon refuses a date that is not in the future or is
    /// more than 30 days ahead.
    public static func untilRange(now: Date, calendar: Calendar) -> ClosedRange<Date> {
        let start = calendar.startOfDay(for: now)
        let tomorrow = calendar.date(byAdding: .day, value: 1, to: start) ?? now
        let last = calendar.date(byAdding: .day, value: maxUntilDays, to: start) ?? now
        return tomorrow...last
    }

    // MARK: The request

    /// The one change this sheet asks for. `until` is the picked day, in the caller's zone.
    public func request(repo: String, number: Int, calendar: Calendar, now: Date) -> PerriQueueActRequest {
        let verb: PerriQueueVerb = {
            switch kind { case .deferPR: return .deferPR; case .ignore: return .ignore; case .hold: return .hold }
        }()
        var req = PerriQueueActRequest(op: verb, repo: repo, number: number,
                                       reason: reason.trimmingCharacters(in: .whitespaces))
        if kind == .deferPR, !person.isEmpty { req.deferredTo = person }
        if kind != .ignore, hasUntil {
            let range = Self.untilRange(now: now, calendar: calendar)
            req.until = Self.dayString(min(max(until, range.lowerBound), range.upperBound), calendar: calendar)
        }
        if kind == .ignore { req.flags.untilHeadChanges = comesBackOnNewCode }
        return req
    }

    public static func dayString(_ date: Date, calendar: Calendar) -> String {
        let c = calendar.dateComponents([.year, .month, .day], from: date)
        return String(format: "%04d-%02d-%02d", c.year ?? 0, c.month ?? 0, c.day ?? 0)
    }
}

// MARK: - Counts and notices

extension QueueCounts {
    /// The counts of `items` by the group each carries (a row with no group this build knows is Needs you):
    /// the header of a host that sent no `curation`.
    public static func of(_ items: [PrQueueItem]) -> QueueCounts {
        func n(_ g: QueueGroup) -> Int { items.filter { PerriQueueSection.group(of: $0.group) == g }.count }
        return QueueCounts(needsYou: n(.needsYou), bumpsReady: n(.bumpsReady), awaitingAuthor: n(.awaitingAuthor),
                           approvedReplies: n(.approvedReplies), held: n(.held), deferred: n(.deferred), ignored: n(.ignored), ciNotReady: n(.ciNotReady))
    }
}

public enum PerriQueueNotices {
    /// Said under the header when a Mac is not applying the primary's current states.
    public static let statesMayBeOutOfDate = "States may be out of date"

    /// The notice for a mirror state: `live` says nothing; `stale` and a word this build does not know say
    /// the states may be out of date.
    public static func mirror(_ state: PerriMirrorState?) -> String? {
        switch state {
        case .live?, nil:        return nil
        case .stale?, .unknown?: return statesMayBeOutOfDate
        }
    }
}
