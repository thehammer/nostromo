import Foundation

// What the Perri pane's review card and decision cards say, as pure values: the views draw them and never
// compose a sentence. Nothing here renders markup: every string is plain text, drawn as such.

/// The time words a card shows: "7:42 am", 12-hour, lowercase, in the zone given.
enum PerriCardTime {
    static func text(_ date: Date, in zone: TimeZone) -> String {
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX")
        f.timeZone = zone
        f.amSymbol = "am"
        f.pmSymbol = "pm"
        f.dateFormat = "h:mm a"
        return f.string(from: date)
    }

    static func text(ms: Int64, in zone: TimeZone) -> String {
        text(Date(timeIntervalSince1970: TimeInterval(ms) / 1000), in: zone)
    }

    /// "2:05 pm", or "Dec 28, 2:05 pm" for another day than `now`: a bare time would read as today's.
    static func text(_ date: Date, now: Date, in zone: TimeZone) -> String {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = zone
        let time = text(date, in: zone)
        guard !calendar.isDate(date, inSameDayAs: now) else { return time }
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX")
        f.timeZone = zone
        f.dateFormat = "MMM d"
        return "\(f.string(from: date)), \(time)"
    }

    static func text(ms: Int64, now: Date, in zone: TimeZone) -> String {
        text(Date(timeIntervalSince1970: TimeInterval(ms) / 1000), now: now, in: zone)
    }
}

// MARK: - The review card

struct PerriRunCardModel: Equatable {
    enum StartNotice: Equatable {
        case tryAgain
        case failed(PerriRunFailure)
    }

    static let startTitle = "Start review"
    static let stopTitle = "Stop review"

    let headline: String
    let detail: String?
    let progress: Double?
    let showsStart: Bool
    let startEnabled: Bool
    let showsStop: Bool
    let notice: String?

    init(run: PerriRunWire?, host: String, queueWaiting: Int, startNotice: StartNotice? = nil,
         connected: Bool = true, operatorVerified: Bool = true, timeZone: TimeZone = .current) {
        // A run state this build cannot read might be a review in progress: Start stays off.
        startEnabled = connected && operatorVerified && run?.state != .unknown
        guard connected else {
            (headline, detail, notice) = ("Perri on \(host) · Not connected", nil, nil)
            (progress, showsStart, showsStop) = (nil, false, false)
            return
        }
        notice = startNotice.map { "Could not start: " + Self.noticeWords($0, host: host) }
        let nothingWaiting = queueWaiting == 0
        let idle = "Perri on \(host) · "
            + (nothingWaiting ? "Nothing waiting" : "\(Self.plural(queueWaiting, "PR")) waiting")
        guard operatorVerified else {
            headline = idle
            detail = "This Nostromo build is not verified as the operator, so it cannot start or answer reviews"
            (progress, showsStart, showsStop) = (nil, !nothingWaiting, false)
            return
        }
        guard let run else {
            (headline, detail, progress, showsStart, showsStop) = (idle, nil, nil, !nothingWaiting, false)
            return
        }
        switch run.state {
        case .queued:
            (headline, progress, showsStart, showsStop) = ("Starting Perri\u{2026}", nil, false, true)
            detail = Self.startedLine(run, timeZone)
        case .running:
            var line = "Reviewing · \(run.reviewed) of \(run.total)"
            if run.waiting > 0 { line += " · \(Self.plural(run.waiting, "decision")) waiting" }
            headline = line
            progress = run.total > 0 ? min(1, max(0, Double(run.reviewed) / Double(run.total))) : 0
            (showsStart, showsStop) = (false, true)
            detail = Self.startedLine(run, timeZone)
        case .unknown:
            (headline, detail, progress, showsStart, showsStop) = ("Unknown state on \(host)", nil, nil, true, false)
        case .done, .failed:
            (headline, progress, showsStart, showsStop) = (idle, nil, !nothingWaiting, false)
            detail = "Last review" + Self.endedWords(run, host: host)
                + " · " + PerriCardTime.text(ms: run.endedAtMs ?? run.updatedAtMs, in: timeZone)
        }
    }

    // MARK: Words

    private static func plural(_ n: Int, _ noun: String) -> String { n == 1 ? "1 \(noun)" : "\(n) \(noun)s" }

    private static func startedLine(_ run: PerriRunWire, _ zone: TimeZone) -> String {
        let when = PerriCardTime.text(ms: run.startedAtMs, in: zone)
        if run.startedBy.kind == .device { return "Started from \(run.startedBy.name) · \(when)" }
        return "Started on this Mac · \(when)"
    }

    /// ": Done · 21 decided, 6 left for kobe · 3 waiting" or " failed: <reason>".
    private static func endedWords(_ run: PerriRunWire, host: String) -> String {
        switch run.state {
        case .done:
            var line = ": Done · \(run.decided) decided, \(run.leftForHost) left for \(host)"
            if run.waiting > 0 { line += " · \(run.waiting) waiting" }
            return line
        case .failed:
            return " failed: " + failureWords(run.failure, detail: run.stopDetail, host: host)
        default:
            return ""
        }
    }

    static func failureWords(_ failure: PerriRunFailure?, detail: PerriStopDetail?, host: String) -> String {
        switch failure {
        case .githubUnreachable?: return "GitHub is not reachable from \(host)"
        case .claudeUnavailable?: return "Claude is not available on \(host)"
        case .perriDisabled?: return "Perri is not set up on \(host)"
        case .perriStopped?:
            let base = "Perri stopped unexpectedly"
            guard let why = detail.flatMap(stopWords) else { return base }
            return base + " · " + why
        case .unknown?, nil: return "reason not known"
        }
    }

    private static func stopWords(_ detail: PerriStopDetail) -> String? {
        switch detail {
        case .sessionDied: return "the session ended"
        case .daemonRestarted: return "Nostromo restarted"
        case .timedOut: return "it ran past the time limit"
        case .spendCap: return "it reached the spend limit"
        case .stoppedOnMac: return "stopped on this Mac"
        case .unknown: return nil
        }
    }

    private static func noticeWords(_ notice: StartNotice, host: String) -> String {
        switch notice {
        case .tryAgain: return "try again"
        case .failed(let reason): return failureWords(reason, detail: nil, host: host)
        }
    }
}

// MARK: - A decision card

struct PerriDecisionCardModel: Equatable {
    struct Button: Equatable {
        let answer: PerriAnswer
        let label: String
    }

    let headerLead: String
    let headerRest: String
    let memberTitles: [String]
    let detailLine: String?
    let showsAutoTag: Bool
    let recommendationLine: String?
    let confidenceLine: String?
    let incompleteLine: String?
    let autoSkipLine: String?
    let reasoningLine: String?
    let draftText: String?
    let buttons: [Button]
    let statusLine: String?

    var headerLine: String { headerLead + headerRest }

    private let decision: PerriDecisionWire

    init(decision: PerriDecisionWire, host: String, lastResult: PerriAnswerResult? = nil, isSending: Bool = false,
         timeZone: TimeZone = .current) {
        self.decision = decision
        let first = decision.prs.first
        if decision.kind == .batch {
            headerLead = "\(decision.prs.count) " + Self.batchWords(decision.batchLabel)
            headerRest = ""
            memberTitles = decision.prs.map { pr in [pr.title, Self.head(pr)].compactMap { $0 }.joined(separator: " · ") }
            detailLine = nil
        } else {
            let shortRepo = first.map { $0.repo.split(separator: "/").last.map(String.init) ?? $0.repo } ?? ""
            headerLead = first.map { "\(shortRepo) #\($0.number)" } ?? ""
            headerRest = first.map { " · \($0.title) · by \($0.author)" } ?? ""
            memberTitles = []
            detailLine = first.map(Self.detail)
        }
        showsAutoTag = decision.answered?.by.kind == .auto
        recommendationLine = Self.recommendation(decision)
        confidenceLine = Self.confidence(decision.confidence)
        incompleteLine = decision.checksIncomplete || decision.deniedCommands > 0
            ? "Perri could not check everything on this PR" : nil
        autoSkipLine = decision.state == .open ? decision.autoSkip.map { "Not posted by auto mode: " + Self.autoSkipWords($0) } : nil
        reasoningLine = decision.reasoning.isEmpty ? nil
            : "\u{201C}\(decision.reasoning)\u{201D}" + (decision.reasoningRedacted ? " (redacted)" : "")
        draftText = decision.draft.map(Self.plainDraft)
        let inFlight = isSending && (decision.state == .open || decision.state == .left)
        buttons = inFlight ? [] : Self.buttons(for: decision)
        statusLine = inFlight ? "Sending\u{2026}"
            : Self.status(decision, host: host, lastResult: lastResult, zone: timeZone)
    }

    /// What the inline confirmation asks before a posting answer goes.
    func confirmation(for answer: PerriAnswer) -> String {
        if decision.kind == .batch { return "Approve these \(decision.prs.count) PRs on GitHub as you?" }
        let target = decision.prs.first.map { "\($0.repo) #\($0.number)" } ?? "this PR"
        if answer == .requestChanges { return "Request changes on \(target)?" }
        if decision.recommendation == .requestChanges { return "Approve \(target) against Perri's recommendation?" }
        return "Approve \(target)?"
    }

    // MARK: Header and lines

    private static func batchWords(_ label: PerriBatchLabel?) -> String {
        switch label {
        case .dependencyBumps?: return "dependency bumps"
        case .trivialChanges?: return "trivial changes"
        case .cleanPrs?: return "clean PRs"
        case .unknown?, nil: return "PRs"
        }
    }

    private static func detail(_ pr: PerriDecisionPrWire) -> String {
        let ci: String
        switch pr.ci {
        case .success: ci = "CI passed"
        case .failure: ci = "CI failed"
        case .pending: ci = "CI running"
        case .unknown: ci = "CI status unknown"
        }
        let size = pr.changedLines.map { "\($0) \($0 == 1 ? "line" : "lines")" }
        return [size, ci, head(pr)].compactMap { $0 }.joined(separator: " · ")
    }

    /// The commit the review would post on, short.
    private static func head(_ pr: PerriDecisionPrWire) -> String? {
        pr.headSha.isEmpty ? nil : "head " + pr.headSha.prefix(7)
    }

    private static func recommendation(_ d: PerriDecisionWire) -> String? {
        let word: String
        switch d.recommendation {
        case .approve: word = "Approve"
        case .requestChanges: word = "Request changes"
        case .comment: word = "Approve with a comment"
        case .discuss: word = "Discuss"
        case .skip: word = "Skip"
        case .unknown: return nil
        }
        var parts: [String] = []
        if d.counts.blocking > 0 { parts.append("\(d.counts.blocking) blocking") }
        if d.counts.minor > 0 { parts.append("\(d.counts.minor) minor") }
        if d.counts.nit > 0 { parts.append("\(d.counts.nit) \(d.counts.nit == 1 ? "nit" : "nits")") }
        return "Perri recommends: \(word) · " + (parts.isEmpty ? "no findings" : parts.joined(separator: ", "))
    }

    private static func confidence(_ c: PerriConfidence) -> String? {
        switch c {
        case .high: return nil
        case .medium: return "Perri's confidence: medium"
        case .low, .unknown: return "Perri's confidence: low"
        }
    }

    static func autoSkipWords(_ skip: PerriAutoSkip) -> String {
        switch skip {
        case .ownPr: return "authored by you: not auto-reviewed"
        case .repoNotAllowed: return "this repository is not in auto mode's list"
        case .recommendation: return "Perri did not recommend a verdict"
        case .lowConfidence: return "Perri was not confident enough"
        case .checksIncomplete, .commandsDenied: return "Perri could not check everything"
        case .secretInDraft: return "the review may contain a secret: read it first"
        case .batchMember: return "one PR in the batch needs you"
        case .ciNotGreen: return "checks are not green"
        case .turnedOff: return "auto mode was turned off"
        case .rateLimit: return "auto mode hit its hourly limit"
        case .workHost: return "auto mode is not allowed on this Mac"
        case .identityChanged: return "the GitHub account changed"
        case .alreadyReviewed: return "you already reviewed this head"
        case .unsafeText: return "her text has a link, mention or HTML"
        case .authorNotTrusted: return "the author is not a member or collaborator"
        case .unknown: return "auto mode did not post this"
        }
    }

    /// The draft exactly as it would post, as text and nothing else: never markdown, never a link.
    private static func plainDraft(_ draft: PerriDraftWire) -> String {
        if draft.body.isEmpty && draft.comments.isEmpty { return "(empty)" }
        var text = draft.body
        for c in draft.comments {
            let side = c.side == "left" ? "left" : "right"
            text += (text.isEmpty ? "" : "\n\n") + "\(c.path):\(c.line) (\(side))\n\(c.body)"
        }
        return text
    }

    // MARK: Buttons

    private static func buttons(for d: PerriDecisionWire) -> [Button] {
        guard d.state == .open || d.state == .left, d.recommendation != .discuss, d.recommendation != .skip else { return [] }
        var offered = d.answers.filter { $0 == .approve || $0 == .requestChanges }
        let recommended: PerriAnswer? = {
            switch d.recommendation {
            case .approve, .comment: return .approve
            case .requestChanges: return .requestChanges
            default: return nil
            }
        }()
        if let recommended, let at = offered.firstIndex(of: recommended) {
            offered.remove(at: at)
            offered.insert(recommended, at: 0)
        }
        return offered.map { answer in
            let label: String
            switch answer {
            case .approve: label = d.recommendation == .requestChanges ? "Approve without her comments" : "Approve"
            default: label = "Request changes"
            }
            return Button(answer: answer, label: label)
        }
    }

    // MARK: The status line

    private static func status(_ d: PerriDecisionWire, host: String, lastResult: PerriAnswerResult?,
                               zone: TimeZone) -> String? {
        switch d.state {
        case .unknown:
            return "Unknown state on \(host)"
        case .posting:
            return d.answered?.by.kind == .auto ? "Posting by auto mode\u{2026}" : "Posting\u{2026}"
        case .posted:
            return posted(d, zone: zone)
        case .answeredOnGithub:
            return "Answered on GitHub" + time(d.answered?.at ?? d.endedAt, zone)
        case .notPosted:
            return notPosted(d)
        case .stale:
            return "Changed since Perri read it"
        case .open, .left:
            return openStatus(d, host: host, lastResult: lastResult, zone: zone)
        }
    }

    private static func time(_ date: Date?, _ zone: TimeZone) -> String {
        date.map { " · " + PerriCardTime.text($0, in: zone) } ?? ""
    }

    private static func posted(_ d: PerriDecisionWire, zone: TimeZone) -> String {
        let verb = d.answered?.answer == .requestChanges ? "Changes requested" : "Approved"
        return "\(verb) \(who(d.answered?.by))" + time(d.answered?.at, zone)
    }

    /// "on this Mac" / "from Sample iPhone" / "by auto mode" / "on GitHub".
    private static func who(_ actor: PerriActorWire?) -> String {
        guard let actor else { return "on this Mac" }
        switch actor.kind {
        case .mac: return "on this Mac"
        case .device: return "from \(actor.name)"
        case .auto: return "by auto mode"
        case .github: return "on GitHub"
        case .unknown: return "elsewhere"
        }
    }

    static func notPostedWords(_ reason: PerriNotPostedReason?) -> String {
        switch reason {
        case .headMoved?: return "Changed on GitHub since Perri read it"
        case .prClosed?: return "The PR is closed"
        case .ownPr?: return "This is your own PR"
        case .anchorGone?: return "A commented line is no longer in the diff"
        case .githubUnreachable?: return "GitHub was not reachable: try again"
        case .githubRefused?: return "GitHub refused it"
        case .rateLimited?: return "GitHub is rate-limiting: try again later"
        case .outcomeUnknown?: return "Check it on GitHub: it may have been posted"
        case .turnedOff?: return "Auto mode was turned off"
        case .ciNotGreen?: return "Checks are not green"
        case .identityChanged?: return "The GitHub account changed"
        case .unknown?, nil: return "Not posted"
        }
    }

    private static func notPosted(_ d: PerriDecisionWire) -> String {
        let reason = notPostedWords(d.outcome?.reason)
        let posted = d.outcome?.reviewIds.count ?? 0
        return posted > 0 ? "Posted to \(posted) of \(d.prs.count) PRs · " + reason : reason
    }

    private static func openStatus(_ d: PerriDecisionWire, host: String, lastResult: PerriAnswerResult?,
                                   zone: TimeZone) -> String? {
        if d.recommendation == .discuss { return "Perri wants to talk this through" }
        if d.recommendation == .skip { return "Perri skipped this PR" }
        // What came of a click here outranks who left it earlier.
        if let line = lastResult.flatMap({ resultWords($0, host: host) }) { return line }
        if d.state == .left, let answered = d.answered, answered.answer == .leave, answered.by.kind == .device {
            return "Left for \(host) from \(answered.by.name)" + time(answered.at, zone)
        }
        return nil
    }

    private static func resultWords(_ result: PerriAnswerResult, host: String) -> String? {
        switch result {
        case .answeredElsewhere(let by, let answer):
            let what: String
            switch answer {
            case .approve: what = "approved"
            case .requestChanges: what = "requested changes"
            case .leave: what = "left for \(host)"
            case .unknown: what = "answered"
            }
            return "Already \(what) \(who(by))"
        case .saveFailed, .notOperatorApp: return "Could not post: try again"
        case .notSent: return "Not sent: try again"
        case .changedSinceShown: return "This review changed. Look at it again before posting."
        case .notOffered: return "Not posted: that answer is no longer offered"
        case .stale: return "Not posted: changed since Perri read it"
        case .notOpen: return "Not posted: this decision is no longer open"
        case .unknown: return "Unknown reply: check it on GitHub"
        case .accepted: return nil
        }
    }
}

// MARK: - Order

enum PerriDecisionsOrder {
    /// Open and left first, then posting, then the ended ones; the daemon's order within each group.
    static func sorted(_ decisions: [PerriDecisionWire]) -> [PerriDecisionWire] {
        func rank(_ d: PerriDecisionWire) -> Int {
            switch d.state {
            case .open, .left: return 0
            case .posting: return 1
            default: return 2
            }
        }
        return decisions.enumerated()
            .sorted { (rank($0.element), $0.offset) < (rank($1.element), $1.offset) }
            .map(\.element)
    }
}
