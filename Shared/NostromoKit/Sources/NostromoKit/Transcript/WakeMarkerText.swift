import Foundation

/// What a muted marker in the transcript's user slot says, and where a click on it goes.
///
/// A marker stands in for a turn the user did not type but the agent received (a Mother job notice
/// today; a background-task wake later). The text is built here, once, and drawn as plain text:
/// every mark (`⟲`, the quotes, the state words, `PR #n`) is computed by the app, and the only
/// untrusted text, a job's title, sits inside the quotes after `FoldTextSanitizer`, a cap and quote replacement. So a
/// title cannot draw a second marker, a badge or a tick of its own.
public struct WakeMarkerContent: Equatable {
    /// The one line drawn in the transcript.
    public let line: String
    /// The tooltip, one entry per line.
    public let tooltipLines: [String]
    public let accessibilityLabel: String
    public let target: WakeMarkerTarget
    /// A word of `line` drawn as a small warning-coloured badge (a peer in `bypass` mode); nil for none.
    public let badge: String?
    /// What the marker's Copy menu copies when it is not the turn's raw text (a peer message's body).
    public let copyText: String?
    /// How a Mother job notice is styled (an icon and a tint, chosen by the app); nil for every other marker.
    public let style: MotherNoticeStyle?

    public init(line: String, tooltipLines: [String], accessibilityLabel: String, target: WakeMarkerTarget,
                badge: String? = nil, copyText: String? = nil, style: MotherNoticeStyle? = nil) {
        self.line = line
        self.tooltipLines = tooltipLines
        self.accessibilityLabel = accessibilityLabel
        self.target = target
        self.badge = badge
        self.copyText = copyText
        self.style = style
    }
}

/// How a Mother job notice looks: a style, never a colour, so the Mac and the phone can share it. Chosen
/// from the job's state by `WakeMarkerText.style(forState:)`; an unknown state is `neutral`.
public enum MotherNoticeStyle: Equatable {
    case succeeded
    case failed
    /// The job needs the operator.
    case attention
    case running
    case cancelled
    case neutral
}

/// The event card the phone draws for one Mother notice, or for a run of notices for one job
/// (`NoticeRuns`): the latest state, how many updates it stands for, and each update's detail line.
public struct MotherNoticeCard: Equatable {
    public let style: MotherNoticeStyle
    /// `<title> <state words> · $1.21 · PR #195`, or `N Mother updates` for a turn with several jobs.
    public let headline: String
    /// How many notice turns this card stands for (1 when it is not a run).
    public let updateCount: Int
    /// Every update's detail lines, oldest first.
    public let detailLines: [String]
    /// The text the agent received for the card's own (latest) turn, as the daemon wrote it. Drawn
    /// literally and monospaced when the card is expanded; never parsed.
    public let rawText: String
    public let accessibilityLabel: String
}

/// What a click on a marker opens.
public enum WakeMarkerTarget: Equatable {
    case motherJob(id: String)
    /// Several jobs: the first one opens, with the Mother focus's list in view.
    case motherJobs(ids: [String])
    /// A background task: its window opens.
    case backgroundTask(id: String)
    /// Several background events: the pane's background list opens.
    case backgroundTasks(ids: [String])
    case none
}

public enum WakeMarkerText {

    /// The marker mark every line starts with.
    public static let mark = "⟲"

    /// Longest title in the one-line marker, ellipsis included.
    public static let lineTitleLimit = 80
    /// Longest title in a tooltip or accessibility line, ellipsis included.
    public static let tooltipTitleLimit = 120
    /// Most jobs listed in a tooltip; the rest are counted.
    public static let tooltipJobLimit = 20

    /// Every double-quote scalar a title could use to close the quoted region.
    private static let doubleQuotes: Set<Unicode.Scalar> = [
        "\"", "\u{201C}", "\u{201D}", "\u{201E}", "\u{201F}", "\u{2033}", "\u{2036}",
        "\u{FF02}", "\u{275D}", "\u{275E}", "\u{301D}", "\u{301E}", "\u{301F}", "\u{02BA}",
    ]

    /// Longest reason shown (the daemon caps it at 160 too).
    private static let reasonLimit = 160

    /// Longest unknown state shown as text.
    private static let stateLimit = 24

    /// The marker for a Mother job notice.
    public static func motherNotice(_ items: [MotherNoticeItemWire]) -> WakeMarkerContent {
        guard let first = items.first else {
            return WakeMarkerContent(line: "\(mark) Mother update", tooltipLines: [],
                                     accessibilityLabel: "Mother update.", target: .none)
        }
        if items.count == 1 {
            let tooltip = detail(first, titleLimit: tooltipTitleLimit)
            return WakeMarkerContent(
                line: "\(mark) Mother: \(stateWords(first.state)) \"\(title(first, limit: lineTitleLimit))\"\(costSuffix(first))\(prSuffix(first))",
                tooltipLines: [tooltip],
                accessibilityLabel: "Mother update: \(stateWords(first.state)), \(title(first, limit: tooltipTitleLimit))\(spokenExtras(first)).",
                target: .motherJob(id: first.jobId),
                style: style(forState: first.state))
        }
        var lines = items.prefix(tooltipJobLimit).map { detail($0, titleLimit: tooltipTitleLimit) }
        if items.count > tooltipJobLimit { lines.append("…and \(items.count - tooltipJobLimit) more") }
        return WakeMarkerContent(
            line: "\(mark) \(items.count) Mother updates",
            tooltipLines: lines,
            accessibilityLabel: "\(items.count) Mother updates. " + lines.joined(separator: "; "),
            target: .motherJobs(ids: items.map(\.jobId)),
            style: style(of: items))
    }

    /// The card for `turn`, a Mother notice turn, in its `role` in the list; nil for a turn that is not a
    /// notice, one that is hidden in a run, or one sent from a device.
    public static func motherCard(for turn: DaemonTurn, role: NoticeRuns.Role) -> MotherNoticeCard? {
        guard turn.sentFrom == nil, case .motherJobNotice(let items)? = turn.origin else { return nil }
        switch role {
        case .hidden: return nil
        case .plain: return motherCard(turns: [items], rawText: turn.userInput)
        case .card(let updates): return motherCard(turns: updates, rawText: turn.userInput)
        }
    }

    /// The style of a job in `state`.
    public static func style(forState state: String) -> MotherNoticeStyle {
        switch state {
        case "succeeded", "pr_merged", "pr_ready": return .succeeded
        case "failed": return .failed
        case "awaiting": return .attention
        case "running", "queued", "pr_opened": return .running
        case "cancelled", "canceled": return .cancelled
        default: return .neutral
        }
    }

    /// The style a turn with several jobs takes: the one that most needs a look.
    private static func style(of items: [MotherNoticeItemWire]) -> MotherNoticeStyle {
        let styles = items.map { style(forState: $0.state) }
        for wanted in [MotherNoticeStyle.failed, .attention] where styles.contains(wanted) { return wanted }
        return styles.last ?? .neutral
    }

    /// The card for the notice turns of a run, oldest first (one turn when it is not a run): the latest
    /// turn's state as the headline, every turn's detail lines under it. Nil with no item to show.
    public static func motherCard(turns: [[MotherNoticeItemWire]], rawText: String = "") -> MotherNoticeCard? {
        guard let latest = turns.last, let first = latest.first else { return nil }
        let count = turns.count
        let headline: String
        let spoken: String
        if latest.count == 1 {
            headline = "\(title(first, limit: lineTitleLimit)) \(stateWords(first.state))\(costSuffix(first))\(prSuffix(first))"
            spoken = "\(title(first, limit: tooltipTitleLimit)) \(stateWords(first.state))\(spokenExtras(first))"
        } else {
            headline = "\(latest.count) Mother updates"
            spoken = headline
        }
        let updates = count > 1 ? ", \(count) updates" : ""
        return MotherNoticeCard(
            style: latest.count == 1 ? style(forState: first.state) : style(of: latest),
            headline: headline,
            updateCount: count,
            detailLines: turns.flatMap { $0.prefix(tooltipJobLimit).map { detail($0, titleLimit: tooltipTitleLimit) } },
            rawText: rawText,
            accessibilityLabel: "Mother: \(spoken)\(updates). Not typed by you.")
    }

    /// The marker for a background task wake. State-first, like the Mother marker. `omitted` counts
    /// events the daemon dropped past its cap; they only count toward the total.
    public static func taskWake(_ items: [TaskWakeItemWire], omitted: Int) -> WakeMarkerContent {
        let total = items.count + max(0, omitted)
        guard let first = items.first else {
            return WakeMarkerContent(line: "\(mark) Background event", tooltipLines: [],
                                     accessibilityLabel: "Background event.", target: .none)
        }
        if total == 1 {
            let words = wakeWords(first)
            let desc = wakeDescription(first, limit: lineTitleLimit)
            let tipDesc = wakeDescription(first, limit: tooltipTitleLimit)
            let line = desc.isEmpty ? "\(mark) \(words)" : "\(mark) \(words) \"\(desc)\""
            return WakeMarkerContent(
                line: line,
                tooltipLines: [wakeDetail(first, limit: tooltipTitleLimit)],
                accessibilityLabel: tipDesc.isEmpty ? "\(wakeAXPrefix(first))." : "\(wakeAXPrefix(first)), \(tipDesc).",
                target: first.taskId.map { .backgroundTask(id: $0) } ?? .none)
        }
        var lines = items.prefix(tooltipJobLimit).map { wakeDetail($0, limit: tooltipTitleLimit) }
        // The rest is what is not listed: past the limit, and the events the daemon dropped.
        if total > lines.count { lines.append("…and \(total - lines.count) more") }
        return WakeMarkerContent(
            line: "\(mark) \(total) background events",
            tooltipLines: lines,
            accessibilityLabel: "\(total) background events. " + lines.joined(separator: "; "),
            target: .backgroundTasks(ids: items.compactMap(\.taskId)))
    }

    // MARK: Pieces

    /// `<Kind>: <outcome words>`, or `Background event` for an item with nothing to name.
    private static func wakeWords(_ item: TaskWakeItemWire) -> String {
        if item.kind == "other", item.outcome == "event", item.description.isEmpty { return "Background event" }
        return "\(kindWords(item.kind)): \(outcomeWords(item))"
    }

    private static func wakeAXPrefix(_ item: TaskWakeItemWire) -> String {
        "Background \(kindWords(item.kind)): \(outcomeWords(item))"
    }

    private static func wakeDetail(_ item: TaskWakeItemWire, limit: Int) -> String {
        let desc = wakeDescription(item, limit: limit)
        let words = "\(kindWords(item.kind)): \(outcomeWords(item))"
        return desc.isEmpty ? words : "\(words) \"\(desc)\""
    }

    private static func kindWords(_ kind: String) -> String {
        switch kind {
        case "shell": return "Shell"
        case "monitor": return "Monitor"
        case "agent": return "Agent"
        default: return "Background task"
        }
    }

    private static func outcomeWords(_ item: TaskWakeItemWire) -> String {
        switch item.outcome {
        case "new_output": return "new output"
        case "completed": return item.kind == "agent" ? "finished" : "completed"
        case "failed": return "failed"
        case "stopped": return "stopped"
        case "ended": return "ended"
        case "event": return "event"
        default: return plainWords(item.outcome)
        }
    }

    /// The sanitised, quote-neutralised, capped description; empty when there is none.
    private static func wakeDescription(_ item: TaskWakeItemWire, limit: Int) -> String {
        let clean = neutralised(item.description)
        return clean.isEmpty ? "" : capped(clean, to: limit)
    }

    /// Double quotes become `'` so text cannot close the quoted region and forge what follows.
    /// Scalar level: a quote with a combining mark after it is one Character, but still a quote.
    private static func neutralised(_ text: String) -> String {
        let scalars = FoldTextSanitizer.sanitize(text).unicodeScalars.map { doubleQuotes.contains($0) ? "'" : $0 }
        return String(String.UnicodeScalarView(scalars)).trimmingCharacters(in: .whitespaces)
    }

    /// `<state words> "<title>"` (· PR #n). The state comes first so tail truncation never hides it.
    private static func detail(_ item: MotherNoticeItemWire, titleLimit: Int) -> String {
        "\(stateWords(item.state)) \"\(title(item, limit: titleLimit))\"\(costSuffix(item))\(prSuffix(item))\(reasonSuffix(item))"
    }

    private static func prSuffix(_ item: MotherNoticeItemWire) -> String {
        item.prNumber.map { " · PR #\($0)" } ?? ""
    }

    /// ` · $1.21`, drawn by the app from whole cents; empty without a cost.
    private static func costSuffix(_ item: MotherNoticeItemWire) -> String {
        item.costCents.map { " · " + money($0) } ?? ""
    }

    private static func money(_ cents: Int) -> String {
        let rest = cents % 100
        return "$\(cents / 100)." + (rest < 10 ? "0" : "") + "\(rest)"
    }

    /// ` · <reason>`: the notice's reason as sanitised, quote-neutralised, capped text; empty without one.
    private static func reasonSuffix(_ item: MotherNoticeItemWire) -> String {
        guard let reason = item.reason else { return "" }
        let clean = neutralised(reason)
        return clean.isEmpty ? "" : " · " + capped(clean, to: reasonLimit)
    }

    /// `, 1 dollar 21, pull request 195`: what VoiceOver adds after the title; empty without either.
    private static func spokenExtras(_ item: MotherNoticeItemWire) -> String {
        var out = ""
        if let cents = item.costCents { out += ", " + spokenCost(cents) }
        if let pull = item.prNumber { out += ", pull request \(pull)" }
        return out
    }

    private static func spokenCost(_ cents: Int) -> String {
        let dollars = cents / 100, rest = cents % 100
        let d = "\(dollars) dollar" + (dollars == 1 ? "" : "s")
        if dollars == 0 { return "\(rest) cent" + (rest == 1 ? "" : "s") }
        return rest == 0 ? d : "\(d) \(rest)"
    }

    private static func title(_ item: MotherNoticeItemWire, limit: Int) -> String {
        // Double quotes become `'` so the title cannot close the quoted region and forge what follows.
        // Scalar level: a quote with a combining mark after it is one Character, but still a quote.
        let scalars = FoldTextSanitizer.sanitize(item.title).unicodeScalars.map { doubleQuotes.contains($0) ? "'" : $0 }
        let clean = String(String.UnicodeScalarView(scalars))
            .trimmingCharacters(in: .whitespaces)
        return capped(clean.isEmpty ? "Untitled job" : clean, to: limit)
    }

    /// `state` as words. An unknown state is shown as text, but only as plain words (letters,
    /// digits, spaces, `-`), so it cannot carry a mark either.
    static func stateWords(_ state: String) -> String {
        switch state {
        case "succeeded": return "succeeded"
        case "failed": return "failed"
        case "cancelled", "canceled": return "cancelled"
        case "awaiting": return "needs you"
        case "pr_merged": return "PR merged"
        case "pr_opened": return "PR opened"
        case "pr_ready": return "PR ready to merge"
        case "running": return "running"
        case "queued": return "queued"
        default:
            return plainWords(state)
        }
    }

    /// An unknown state as plain words: ASCII letters, digits, spaces and `-` only (`_` is a space),
    /// at most `stateLimit` characters; `updated` when nothing is left.
    private static func plainWords(_ state: String) -> String {
        var words = ""
        for scalar in FoldTextSanitizer.sanitize(state).unicodeScalars.prefix(256) {
            if scalar == "_" || scalar == " " {
                words.append(" ")
            } else if scalar == "-" || (scalar.isASCII && (scalar.properties.isAlphabetic || ("0"..."9").contains(scalar))) {
                words.unicodeScalars.append(scalar)
            }
        }
        let trimmed: String = capped(words.trimmingCharacters(in: CharacterSet.whitespaces), to: stateLimit)
        return trimmed.isEmpty ? "updated" : trimmed
    }

    /// `text` cut to at most `limit` characters, ending in `…` when it was cut.
    private static func capped(_ text: String, to limit: Int) -> String {
        guard text.count > limit else { return text }
        return String(text.prefix(limit - 1)) + "…"
    }
}
