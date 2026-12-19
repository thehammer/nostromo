// NostromoKit — PerriQueueWording.swift
//
// The one wording table for the curated Perri queue. The Mac and the phone/iPad both read it, so a
// group, a chip or a hidden row's line says the same thing on every surface and no raw enum word
// ("awaiting_author", "held_rule_major") ever reaches the user. Pure: no clock, no locale and no
// zone of its own. Callers pass `now` and the time zone, which is also what makes it testable.
//
// A value this build does not know (`.unknown` of any enum, or a field a newer daemon added) is
// worded neutrally ("Other", "In another group"), never as the raw string. It is shown, not hidden.

import Foundation

// MARK: - The facts the wording reads

/// What the wording needs to know about one row. Both wire shapes (`PrQueueItem` from a `perri_state`
/// frame, `PrListItemModel` from a `pr_list` pane) map to it, so there is one place that words a row.
public struct PerriQueueRowFacts: Equatable {
    public var repo: String
    public var number: Int
    public var title: String
    public var author: String
    public var group: QueueGroup
    /// The daemon sent no group, or one this build does not know (`group` is then Needs you).
    public var groupWasUnknown: Bool
    public var chip: QueueReason
    public var alsoReviewed: AlsoReviewed
    public var ciState: CiState
    public var myLastVerdict: MyVerdict?
    /// When the operator's last review happened, when the caller knows (the wire does not say yet);
    /// "Changes requested" carries "2 days ago" only then.
    public var reviewedAt: Date?
    /// A person's or Perri's note on a hidden row (empty for an automatic row).
    public var note: String
    public var hiddenState: ManualState?
    public var setBy: PerriSetBy?
    public var setAt: Date?
    public var deferredTo: String?
    public var until: Date?
    public var resurfaceOn: [Resurface]
    public var updateType: UpdateType?
    public var ecosystem: Ecosystem?
    public var isDependabot: Bool

    public init(
        repo: String = "", number: Int = 0, title: String = "", author: String = "",
        group: QueueGroup = .needsYou, groupWasUnknown: Bool = false, chip: QueueReason = .unknown,
        alsoReviewed: AlsoReviewed = AlsoReviewed.none, ciState: CiState = .unknown,
        myLastVerdict: MyVerdict? = nil, reviewedAt: Date? = nil, note: String = "",
        hiddenState: ManualState? = nil, setBy: PerriSetBy? = nil, setAt: Date? = nil,
        deferredTo: String? = nil, until: Date? = nil, resurfaceOn: [Resurface] = [],
        updateType: UpdateType? = nil, ecosystem: Ecosystem? = nil, isDependabot: Bool = false
    ) {
        self.repo = repo
        self.number = number
        self.title = title
        self.author = author
        self.group = group
        self.groupWasUnknown = groupWasUnknown
        self.chip = chip
        self.alsoReviewed = alsoReviewed
        self.ciState = ciState
        self.myLastVerdict = myLastVerdict
        self.reviewedAt = reviewedAt
        self.note = note
        self.hiddenState = hiddenState
        self.setBy = setBy
        self.setAt = setAt
        self.deferredTo = deferredTo
        self.until = until
        self.resurfaceOn = resurfaceOn
        self.updateType = updateType
        self.ecosystem = ecosystem
        self.isDependabot = isDependabot
    }
}

extension PrQueueItem {
    /// The row as the wording reads it. A row with no `group` (an older daemon) or one this build does not
    /// know needs the operator, and the note on a row a rule placed is not a typed note (the chip says it).
    public var queueFacts: PerriQueueRowFacts {
        PerriQueueRowFacts(
            repo: repo, number: number, title: title, author: author,
            group: PerriQueueSection.group(of: group), groupWasUnknown: group == .unknown,
            chip: chip ?? .unknown,
            alsoReviewed: alsoReviewed ?? AlsoReviewed.none, ciState: ciState,
            myLastVerdict: myLastVerdict,
            note: hidden?.setBy.kind == .rule ? "" : hidden?.reason ?? "",
            hiddenState: hidden?.state, setBy: hidden?.setBy,
            setAt: hidden?.setAt, deferredTo: hidden?.deferredTo, until: hidden?.until,
            resurfaceOn: hidden?.resurfaceOn ?? [],
            updateType: dependabot?.updateType, ecosystem: dependabot?.ecosystem,
            isDependabot: dependabot != nil
        )
    }
}

extension PrListItemModel {
    /// The row as the wording reads it. A row with no `group` (an older daemon) or one this build does not
    /// know needs the operator, and the note on a row a rule placed is not a typed note (the chip says it).
    public var queueFacts: PerriQueueRowFacts {
        PerriQueueRowFacts(
            repo: repo, number: number, title: title, author: author,
            group: PerriQueueSection.group(of: group), groupWasUnknown: group == .unknown,
            chip: chip ?? .unknown,
            alsoReviewed: alsoReviewed ?? AlsoReviewed.none, ciState: ciState,
            myLastVerdict: myLastVerdict,
            note: setBy?.kind == .rule ? "" : reason ?? "", hiddenState: state, setBy: setBy, setAt: setAt,
            deferredTo: deferredTo, until: until, resurfaceOn: resurfaceOn,
            updateType: updateType, ecosystem: ecosystem,
            isDependabot: updateType != nil || ecosystem != nil
        )
    }
}

// MARK: - Actions

/// What a person can do to a row.
public enum PerriQueueAction: CaseIterable, Equatable {
    case deferPR, ignore, hold, showInNeedsYou, history
}

// MARK: - Wording

public enum PerriQueueWording {

    // MARK: Header

    /// "2 need you · 3 bumps ready · 5 waiting on author · 5 held · 1 checks failing".
    ///
    /// Zero groups are left out, except "0 need you", which always shows. Deferred and ignored are
    /// added together as "N deferred or ignored".
    public static func headerLine(_ counts: QueueCounts) -> String {
        var parts = [counts.needsYou == 1 ? "1 needs you" : "\(counts.needsYou) need you"]
        if counts.bumpsReady > 0 {
            parts.append(counts.bumpsReady == 1 ? "1 bump ready" : "\(counts.bumpsReady) bumps ready")
        }
        if counts.awaitingAuthor > 0 { parts.append("\(counts.awaitingAuthor) waiting on author") }
        if counts.approvedReplies > 0 { parts.append("\(counts.approvedReplies) approved with replies") }
        if counts.held > 0 { parts.append("\(counts.held) held") }
        let parked = counts.deferred + counts.ignored
        if parked > 0 { parts.append("\(parked) deferred or ignored") }
        if counts.ciNotReady > 0 { parts.append("\(counts.ciNotReady) checks failing") }
        return parts.joined(separator: " · ")
    }

    /// The header as one sentence for VoiceOver. `revision` is `nil` until the queue has published:
    /// there is nothing to read yet, which is not the same as nothing to review.
    public static func headerSpoken(_ counts: QueueCounts, revision: Int?) -> String {
        guard revision != nil else { return "The review queue has not loaded yet." }
        var parts = [
            counts.needsYou == 1
                ? "1 pull request needs you"
                : "\(counts.needsYou) pull requests need you"
        ]
        if counts.bumpsReady > 0 {
            parts.append(
                counts.bumpsReady == 1
                    ? "1 bump is ready to approve"
                    : "\(counts.bumpsReady) bumps are ready to approve together")
        }
        if counts.awaitingAuthor > 0 { parts.append("\(counts.awaitingAuthor) waiting on the author") }
        if counts.approvedReplies > 0 { parts.append("\(counts.approvedReplies) approved with replies since") }
        if counts.held > 0 { parts.append("\(counts.held) held") }
        let parked = counts.deferred + counts.ignored
        if parked > 0 { parts.append("\(parked) deferred or ignored") }
        if counts.ciNotReady > 0 {
            parts.append(
                counts.ciNotReady == 1
                    ? "1 with checks failing or pending"
                    : "\(counts.ciNotReady) with checks failing or pending")
        }
        return list(parts, conjunction: "and") + "."
    }

    /// A section title.
    public static func groupTitle(_ group: QueueGroup) -> String {
        switch group {
        case .needsYou:           return "Needs you"
        case .bumpsReady:         return "Bumps ready to approve together"
        case .awaitingAuthor:     return "Waiting on author"
        case .approvedReplies:    return "Approved, replies"
        case .held:               return "Held"
        case .deferred, .ignored: return "Deferred / ignored"
        case .ciNotReady:         return "Checks failing or pending"
        case .unknown:            return "In another group"
        }
    }

    // MARK: Chip

    /// The reason chip, with "+ also reviewed by someone else" when another human weighed in.
    /// `now` makes "Changes requested 2 days ago" relative.
    public static func chip(_ row: PerriQueueRowFacts, now: Date) -> String {
        let base = chipBase(row, now: now)
        switch row.alsoReviewed {
        case .reviewed:         return base + " + also reviewed by someone else"
        case .changesRequested: return base + " + also changes requested by someone else"
        case .none, .unknown:   return base
        }
    }

    private static func chipBase(_ row: PerriQueueRowFacts, now: Date) -> String {
        switch row.chip {
        case .reviewRequested:         return "Review requested"
        case .reviewRequestedAgain:    return "Review requested again"
        case .newPr:                   return "New PR"
        case .authorReplied:           return "Author replied"
        case .newCommits:              return "New commits"
        case .reviewDismissed:         return "Your review was dismissed"
        case .mentionedYou:            return "Mentioned you"
        case .readyAgain:              return "Ready for review again"
        case .bumpReady:               return "Bump ready"
        case .waitingChangesRequested: return withAge("Changes requested", since: row.reviewedAt, now: now)
        case .waitingCommented:        return withAge("Commented", since: row.reviewedAt, now: now)
        case .heldRuleMajor:           return "Major bump · held by rule"
        case .heldRuleActions:         return "GitHub Actions bump · held by rule"
        case .heldRuleOurCommits:      return "Has our commits: needs someone else's approval"
        case .heldRuleUnknownUpdate:   return "Unknown update · held by rule"
        case .newTargetVersion:        return "New version since it was held"
        case .checksFailing:           return "Checks failing"
        case .checksRunning:           return "Checks running"
        case .factsMissing:            return "Details not loaded yet"
        case .manualHold:              return "Held"
        case .manualDefer:             return "Deferred"
        case .manualIgnore:            return "Ignored"
        case .shownByHand:             return "Shown by you"
        case .unknown:                 return "Other"
        }
    }

    private static func withAge(_ text: String, since: Date?, now: Date) -> String {
        guard let since else { return text }
        return "\(text) \(relative(since, now: now))"
    }

    // MARK: Hidden row

    /// Who set the state and when, and what brings the row back:
    /// "Perri, Mon · comes back on a new commit", "you on iPhone just now · comes back 22 Dec",
    /// "Held by rule · comes back when the bump's version changes".
    public static func hiddenLine(_ row: PerriQueueRowFacts, now: Date, zone: TimeZone) -> String {
        let back = comesBack(row, zone: zone)
        guard let setBy = row.setBy else {
            if row.group == .approvedReplies { return approvedLine(back) }
            guard let back else { return "" }
            return capitalised(back)
        }
        let who: String
        var when: When? = row.setAt.map { absoluteOrRelative($0, now: now, zone: zone) }
        switch setBy.kind {
        case .operator:
            who = setBy.label.isEmpty ? "you" : "you on \(setBy.label)"
        case .perri:
            who = "Perri"
        case .rule:
            // An automatic placement, not a person's: say what the rule did, not when (the time is
            // when the queue last placed the row, which tells nobody anything).
            switch row.group {
            case .awaitingAuthor: who = "Waiting on the author"
            case .approvedReplies: who = "Approved at this commit"
            case .ciNotReady:     who = "Checks not ready"
            case .held:           who = "Held by rule"
            default:              who = "Placed by rule"
            }
            when = nil
        case .import:
            who = "Imported from Perri's notes"
        case .unknown:
            who = "Someone"
        }
        var line = who
        if let when {
            line += when.isRelative ? " \(when.text)" : ", \(when.text)"
        }
        if let back { line += " · \(back)" }
        return line
    }

    private static func approvedLine(_ back: String?) -> String {
        guard let back else { return "Approved at this commit" }
        return "Approved at this commit · \(back)"
    }

    /// "comes back on a new commit", "comes back 22 Dec", "comes back when the bump's version
    /// changes", "comes back when someone asks you again"; joined when several apply. `nil` when
    /// nothing is known to bring the row back.
    private static func comesBack(_ row: PerriQueueRowFacts, zone: TimeZone) -> String? {
        var parts: [String] = []
        let order: [Resurface] = [.newHead, .until, .rerequested, .targetVersion, .authorActivity, .checksGreen]
        for kind in order where row.resurfaceOn.contains(kind) {
            switch kind {
            case .newHead:
                parts.append("on a new commit")
            case .until:
                if let until = row.until { parts.append(dayMonth(until, zone: zone)) }
            case .rerequested:
                parts.append("when someone asks you again")
            case .targetVersion:
                parts.append("when the bump's version changes")
            case .authorActivity:
                parts.append("when the author replies")
            case .checksGreen:
                parts.append("when checks pass")
            case .unknown:
                break
            }
        }
        if parts.isEmpty {
            switch row.group {
            case .awaitingAuthor: parts = ["when the author replies"]
            case .approvedReplies: parts = ["on a new commit", "a mention", "a new review request"]
            case .ciNotReady:     parts = ["when checks pass"]
            default:              break
            }
        }
        guard !parts.isEmpty else { return nil }
        return "comes back " + list(parts, conjunction: "or")
    }

    /// The note a person or Perri typed, when there is one.
    public static func note(_ row: PerriQueueRowFacts) -> String? {
        row.note.isEmpty ? nil : row.note
    }

    // MARK: Dependabot

    /// "Patch · npm", "Minor · Composer", "Major · GitHub Actions"; `nil` for a row that is not a bump.
    public static func bump(_ row: PerriQueueRowFacts) -> String? {
        guard row.isDependabot else { return nil }
        let size: String
        switch row.updateType {
        case .patch?:   size = "Patch"
        case .minor?:   size = "Minor"
        case .major?:   size = "Major"
        case .unknown?: size = "Other"
        case nil:       size = "Update"
        }
        let eco: String?
        switch row.ecosystem {
        case .npm?:      eco = "npm"
        case .actions?:  eco = "GitHub Actions"
        case .composer?: eco = "Composer"
        case .other?:    eco = "Other"
        case .unknown?:  eco = "Other"
        case nil:        eco = nil
        }
        return [size, eco].compactMap { $0 }.joined(separator: " · ")
    }

    // MARK: Spoken

    /// One row for VoiceOver: what it is, why it is there, and (hidden) who parked it and when it comes back.
    public static func spokenRow(_ row: PerriQueueRowFacts, now: Date, zone: TimeZone) -> String {
        var first = "Pull request \(row.number), \(row.title), in \(row.repo)"
        if !row.author.isEmpty { first += " by \(row.author)" }
        var parts = [first, chip(row, now: now)]
        if let bump = bump(row) { parts.append(bump) }
        switch row.ciState {
        case .success: parts.append("checks passing")
        case .failure: parts.append("checks failing")
        case .pending: parts.append("checks running")
        case .unknown: break
        }
        if row.group != .needsYou && row.group != .bumpsReady {
            parts.append(groupTitle(row.group))
            let line = hiddenLine(row, now: now, zone: zone)
            if !line.isEmpty { parts.append(line) }
            if let note = note(row) { parts.append(note) }
        }
        return parts.joined(separator: ". ") + "."
    }

    // MARK: Actions

    /// "Defer…", "Ignore…", "Hold…", "Show in Needs you", "History". The ellipsis says the action asks
    /// for a note first.
    public static func actionName(_ action: PerriQueueAction) -> String {
        switch action {
        case .deferPR:        return "Defer…"
        case .ignore:         return "Ignore…"
        case .hold:           return "Hold…"
        case .showInNeedsYou: return "Show in Needs you"
        case .history:        return "History"
        }
    }

    /// Every action's name, in the order a menu lists them.
    public static var actionNames: [String] {
        PerriQueueAction.allCases.map { actionName($0) }
    }

    // MARK: Time

    private struct When {
        let text: String
        let isRelative: Bool
    }

    /// Within a day: relative ("just now", "3 hours ago"). Within a week: the weekday ("Mon").
    /// Otherwise the day and month ("22 Dec").
    private static func absoluteOrRelative(_ date: Date, now: Date, zone: TimeZone) -> When {
        let age = now.timeIntervalSince(date)
        if age < 24 * 3600 { return When(text: relative(date, now: now), isRelative: true) }
        if age < 7 * 24 * 3600 { return When(text: format(date, "EEE", zone), isRelative: false) }
        return When(text: dayMonth(date, zone: zone), isRelative: false)
    }

    /// "just now", "5 minutes ago", "3 hours ago", "2 days ago", "3 weeks ago". A time in the future
    /// (a clock that ran ahead) is "just now".
    static func relative(_ date: Date, now: Date) -> String {
        let seconds = Int(now.timeIntervalSince(date))
        if seconds < 60 { return "just now" }
        let minutes = seconds / 60
        if minutes < 60 { return minutes == 1 ? "1 minute ago" : "\(minutes) minutes ago" }
        let hours = minutes / 60
        if hours < 24 { return hours == 1 ? "1 hour ago" : "\(hours) hours ago" }
        let days = hours / 24
        if days < 14 { return days == 1 ? "1 day ago" : "\(days) days ago" }
        return "\(days / 7) weeks ago"
    }

    private static func dayMonth(_ date: Date, zone: TimeZone) -> String {
        format(date, "d MMM", zone)
    }

    private static func format(_ date: Date, _ pattern: String, _ zone: TimeZone) -> String {
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX")
        f.timeZone = zone
        f.dateFormat = pattern
        return f.string(from: date)
    }

    // MARK: Text

    private static func list(_ parts: [String], conjunction: String) -> String {
        switch parts.count {
        case 0:  return ""
        case 1:  return parts[0]
        case 2:  return "\(parts[0]) \(conjunction) \(parts[1])"
        default: return parts.dropLast().joined(separator: ", ") + " \(conjunction) \(parts[parts.count - 1])"
        }
    }

    private static func capitalised(_ text: String) -> String {
        text.prefix(1).uppercased() + text.dropFirst()
    }
}
