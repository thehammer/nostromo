// NostromoKit — PerriDecisionCardModel.swift
//
// One of Perri's decisions as the phone shows it, as a pure value: the facts the Mac sent
// (`PerriDeviceDecisionCard`), what this device may do, what it read of the drafted review and where its own
// answer stands, turned into lines and buttons. The view draws it and composes nothing.
//
// An enabled button posts a review to GitHub as the operator, so the rules are here, not in the view:
//   * a posting answer needs Act, an accepted device, an open gate, an open decision and a card whose digest
//     the phone reproduces itself;
//   * an answer that posts Perri's text also needs that text read to its end on this phone;
//   * a protected PR, or a decision to talk through, offers Leave only, whatever the Mac listed;
//   * what is signed is what is computed here (`localDigest`, `reviewDigest(for:)`), never the frame's digest.
//
// A title, a name or the reasoning can hold a hidden or direction-changing character: each is drawn as its
// visible token, as on the approval card.

import Foundation

/// Where this phone's own answer to a decision stands. Data only.
public struct PerriAnswerAttempt: Equatable {
    public enum Phase: Equatable {
        /// Face ID is up (or about to be): nothing was signed for this tap yet.
        case authenticating
        /// Signed: on its way, or waiting for a connection within its minute.
        case sending
        /// The Mac took it.
        case accepted
        case answeredElsewhere(by: String, answer: PerriDeviceAnswer)
        case refused(ActRefusalReason?)
        /// It was not sent within its minute, and never will be.
        case expired
    }

    /// Names this tap, on this phone only: not the action id.
    public let id: String
    public let answer: PerriDecideAnswer
    /// The offer it answered. A decision offered again has another.
    public let nonce: String
    public internal(set) var phase: Phase

    public init(id: String, answer: PerriDecideAnswer, nonce: String, phase: Phase) {
        self.id = id
        self.answer = answer
        self.nonce = nonce
        self.phase = phase
    }
}

/// What this phone showed of a decision's drafted review. There is no text in it.
public struct PerriReviewReading: Equatable {
    public let event: PerriDeviceReviewEvent
    /// The digest of what was drawn.
    public let digest: String
    /// Its end was on screen for a second.
    public let isRead: Bool

    public init(event: PerriDeviceReviewEvent, digest: String, isRead: Bool) {
        self.event = event
        self.digest = digest
        self.isRead = isRead
    }
}

/// Everything one decision card is drawn from.
public struct PerriDecisionCardInput: Equatable {
    public var host: String
    public var card: PerriDeviceDecisionCard
    public var gate: PerriDeviceGate
    /// This device holds Act, under its own key.
    public var holdsAct: Bool
    /// The Mac accepted this device.
    public var isAccepted: Bool
    /// The paired Mac says this Mac is not connected to it.
    public var isAway: Bool
    /// An answer could go out now.
    public var canSend: Bool
    /// This device's own name, as the Mac records it.
    public var device: String
    public var reading: PerriReviewReading?
    public var attempt: PerriAnswerAttempt?
    public var now: Date
    public var timeZone: TimeZone

    public init(host: String, card: PerriDeviceDecisionCard, gate: PerriDeviceGate = .open, holdsAct: Bool = true,
                isAccepted: Bool = true, isAway: Bool = false, canSend: Bool = true, device: String,
                reading: PerriReviewReading? = nil, attempt: PerriAnswerAttempt? = nil, now: Date,
                timeZone: TimeZone = .current) {
        self.host = host
        self.card = card
        self.gate = gate
        self.holdsAct = holdsAct
        self.isAccepted = isAccepted
        self.isAway = isAway
        self.canSend = canSend
        self.device = device
        self.reading = reading
        self.attempt = attempt
        self.now = now
        self.timeZone = timeZone
    }
}

public struct PerriDecisionCardModel: Equatable {

    public struct Button: Equatable {
        public let answer: PerriDecideAnswer
        public let label: String
        /// The answer Perri recommends.
        public let isRecommended: Bool
        public let isEnabled: Bool
    }

    public let input: PerriDecisionCardInput
    /// The digest of the card as this phone shows it. This is what an answer signs.
    public let localDigest: String
    public private(set) var buttons: [Button] = []

    public init(_ input: PerriDecisionCardInput) {
        self.input = input
        localDigest = PerriDecisionDigest.digest(of: PerriDecisionDigest.cardBytes(input.card))
        buttons = makeButtons()
    }

    public var card: PerriDeviceDecisionCard { input.card }
    public var host: String { input.host }
    /// The phone reproduces the Mac's digest: it reads every fact of the card as the Mac does.
    public var digestMatches: Bool { localDigest == card.cardDigest }

    private var isOpen: Bool { card.state == .open }
    private var isBatch: Bool { card.kind == .batch }

    // MARK: - What it is about

    /// `admin-portal #6463`, or `5 dependency bumps`.
    public var headerLead: String {
        isBatch ? ActCopy.perriBatch(card.prs.count, label: card.batchLabel) : card.prs.first.map(Self.name) ?? ""
    }

    /// ` · Fix referral status filter · by dana-k`; empty for a batch.
    public var headerRest: String {
        guard !isBatch, let pr = card.prs.first else { return "" }
        return " · \(Self.shown(pr.title)) · by \(Self.shown(pr.author))"
    }

    /// `418 lines · CI passed`. A batch has only its worst checks.
    public var detailLine: String {
        let worst: [CiState] = [.failure, .pending, .unknown, .success]
        let ci = worst.first { state in card.prs.contains { $0.ci == state } } ?? .unknown
        let checks = ActCopy.perriChecks(ci)
        guard !isBatch, let lines = card.prs.first?.changedLines else { return checks }
        return "\(lines) \(lines == 1 ? "line" : "lines") · \(checks)"
    }

    /// A batch's PRs: `web-app #101 · Bump serde from 1.0.210 to 1.0.215`.
    public var memberLines: [String] {
        isBatch ? card.prs.map { "\(Self.name($0)) · \(Self.shown($0.title))" } : []
    }

    private static func name(_ pr: PerriDeviceCardPr) -> String {
        "\(shown(pr.repo.split(separator: "/").last.map(String.init) ?? pr.repo)) #\(pr.number)"
    }

    private static func shown(_ text: String) -> String {
        ApprovalDisplayModel.contextText(text, keepingLineFeeds: false)
    }

    // MARK: - What Perri says

    public var recommendationLine: String? { recommendation.map { "Perri recommends: \($0)" } }

    private var recommendation: String? { ActCopy.perriRecommendation(card.recommendation, isBatch: isBatch) }

    /// `2 blocking, 1 minor`.
    public var countsLine: String {
        let counts = card.counts
        let parts = [
            counts.blocking > 0 ? "\(counts.blocking) blocking" : nil,
            counts.minor > 0 ? "\(counts.minor) minor" : nil,
            counts.nit > 0 ? (counts.nit == 1 ? "1 nit" : "\(counts.nit) nits") : nil,
        ].compactMap { $0 }
        return parts.isEmpty ? "no findings" : parts.joined(separator: ", ")
    }

    /// Her reasoning in quotes, or where to read it.
    public var reasoningLine: String? {
        if card.reasoningWithheld { return ActCopy.perriDetailsOn(host) }
        return card.reasoning.isEmpty ? nil : "\u{201C}\(ApprovalDisplayModel.contextText(card.reasoning))\u{201D}"
    }

    /// The row that opens the drafted review; nil when there is none this phone may read.
    public var readReviewTitle: String? {
        guard isOpen, card.review.hasText, card.review.textWithheld == nil else { return nil }
        switch card.review.commentCount {
        case ...0: return "Read the review"
        case 1:    return "Read the review (1 comment)"
        default:   return "Read the review (\(card.review.commentCount) comments)"
        }
    }

    /// Why the drafted review cannot be read here.
    public var withheldLine: String? {
        guard isOpen, let why = card.review.textWithheld else { return nil }
        // Said once: the reasoning of a protected PR is withheld with the same words.
        if why == .protected, card.reasoningWithheld { return nil }
        return ActCopy.perriTextWithheld(why, host: host)
    }

    public var discussLine: String? {
        isOpen && card.recommendation == .discuss ? ActCopy.perriDiscuss(host: host) : nil
    }

    public var autoSkipLine: String? {
        guard isOpen, let why = card.autoSkip else { return nil }
        return "Not posted by auto mode: \(ActCopy.perriAutoSkip(why))"
    }

    /// Auto mode answered it: the card is tagged.
    public var showsAutoTag: Bool { card.answered?.by.kind == .auto }

    // MARK: - The buttons

    /// The answers this card may offer, before this phone's own attempt is considered. Whatever the Mac listed,
    /// a protected PR and a decision to talk through allow only Leave, and withheld text is never posted.
    private var offered: [PerriDecideAnswer] {
        guard isOpen else { return [] }
        let leaveOnly = card.prs.contains(where: \.protected) || card.review.textWithheld == .protected
            || card.recommendation == .discuss
        var seen = Set<PerriDecideAnswer>()
        return card.answers.compactMap(PerriDecideAnswer.init).filter { answer in
            guard seen.insert(answer).inserted else { return false }
            if answer == .leave { return true }
            return !leaveOnly && !(needsReading(answer) && card.review.textWithheld != nil)
        }
    }

    private func makeButtons() -> [Button] {
        let phase = liveAttempt?.phase
        // Its answer is on its way, or taken: there is nothing left to choose.
        if phase == .sending || phase == .accepted { return [] }
        let canAnswer = isAnswerable && input.canSend && !input.isAway && !isAnswered(phase)
        return offered.map { answer in
            Button(answer: answer, label: label(answer), isRecommended: isRecommended(answer),
                   isEnabled: canAnswer && (!needsReading(answer) || hasRead(for: answer)))
        }
    }

    /// Conditions that hold for every answer: Act, an accepted device, an open gate, an open decision, and a
    /// card the phone reads as the Mac does.
    private var isAnswerable: Bool {
        isOpen && input.holdsAct && input.isAccepted && input.gate == .open && digestMatches
    }

    private func isAnswered(_ phase: PerriAnswerAttempt.Phase?) -> Bool {
        switch phase {
        case .authenticating, .sending, .accepted, .answeredElsewhere: return true
        case .refused, .expired, nil: return false
        }
    }

    private func label(_ answer: PerriDecideAnswer) -> String {
        switch answer {
        case .requestChanges: return "Request changes"
        case .leave:          return "Leave for \(host)"
        case .approve:
            if isBatch { return "Approve all" }
            return card.recommendation == .requestChanges ? "Approve without her comments" : "Approve"
        }
    }

    private func isRecommended(_ answer: PerriDecideAnswer) -> Bool {
        switch card.recommendation {
        case .requestChanges:              return answer == .requestChanges
        case .approve, .comment:           return answer == .approve
        case .discuss, .skip, .unknown:    return false
        }
    }

    public var enabledAnswers: [PerriDecideAnswer] { buttons.filter(\.isEnabled).map(\.answer) }

    /// This phone could post an answer to it: what "needs you" means here. Whether the review was read yet, an
    /// answer on its way and the connection make no difference to that.
    public var canPostHere: Bool { isAnswerable && offered.contains { $0 != .leave } }

    /// Whether `answer` posts Perri's drafted text. A batch's approvals, and an approval of a PR she would
    /// request changes on, are bare.
    public func postsText(_ answer: PerriDecideAnswer) -> Bool {
        switch answer {
        case .requestChanges: return true
        case .leave:          return false
        case .approve:        return !isBatch && card.review.event == .approve && card.review.hasText
        }
    }

    /// Whether `answer` waits for the drafted review to be read to its end: it posts that text, or it
    /// approves over what she would request changes for.
    public func needsReading(_ answer: PerriDecideAnswer) -> Bool {
        postsText(answer) || (needsConfirmation(answer) && !isBatch && card.review.hasText)
    }

    private func hasRead(for answer: PerriDecideAnswer) -> Bool {
        // Approving against her is bare, but what has to be read is the review it overrides.
        reading(for: needsConfirmation(answer) ? .requestChanges : answer)?.isRead == true
    }

    /// What was drawn of the text `answer` posts: a text drawn as the other kind of review is not it.
    private func reading(for answer: PerriDecideAnswer) -> PerriReviewReading? {
        let event: PerriDeviceReviewEvent = answer == .requestChanges ? .requestChanges : .approve
        return input.reading?.event == event ? input.reading : nil
    }

    /// The digest of the review `answer` would post, as this phone computed it; nil when it posts text this
    /// phone has not drawn, so the answer cannot be signed.
    public func reviewDigest(for answer: PerriDecideAnswer) -> String? {
        if postsText(answer) { return reading(for: answer)?.digest }
        let review = answer == .leave ? nil : PerriDecisionDigest.bareApproval
        return PerriDecisionDigest.digest(of: PerriDecisionDigest.reviewBytes(review))
    }

    /// Approving what Perri would request changes on is asked twice.
    public func needsConfirmation(_ answer: PerriDecideAnswer) -> Bool {
        answer == .approve && card.recommendation == .requestChanges
    }

    /// What the Face ID sheet says it is for.
    public func promptReason(for answer: PerriDecideAnswer) -> String {
        let subject = isBatch ? "\(card.prs.count) PRs" : headerLead
        switch answer {
        case .approve:        return "Approve \(subject) on GitHub"
        case .requestChanges: return "Request changes on \(subject)"
        case .leave:          return "Leave \(subject) for \(host)"
        }
    }

    /// The decision in one line, for the Queue tab.
    public var queueText: String {
        guard let recommendation else { return headerLead }
        return "\(headerLead) · Perri recommends \(recommendation)"
    }

    // MARK: - Why it cannot be answered here

    public var blockedLine: String? {
        guard isOpen else { return nil }
        if !input.holdsAct { return ReasonPhrases.answerOn(host: host) }
        if !input.isAccepted { return ActCopy.notAccepted(host: host, device: input.device) }
        switch input.gate {
        case .open:        break
        case .switchedOff: return ActCopy.perriSwitchedOff(host: host)
        case .perriOff:    return ActCopy.perriNotSetUp(host: host)
        case .unknown:     return ReasonPhrases.answerOn(host: host)
        }
        if input.isAway { return ActCopy.hostUnreachable(host) }
        return digestMatches ? nil : ActCopy.perriCantCheckHere(host: host)
    }

    /// What to do before the text can be posted.
    public var hintLine: String? {
        guard blockedLine == nil,
              let unread = buttons.first(where: { needsReading($0.answer) && !hasRead(for: $0.answer) })
        else { return nil }
        return "Read the review to the end to \(unread.answer == .approve ? "approve" : "request changes")"
    }

    // MARK: - Where it stands

    /// This phone's attempt for the offer on screen. One for an older offer is history.
    private var liveAttempt: PerriAnswerAttempt? {
        input.attempt.flatMap { $0.nonce == card.nonce ? $0 : nil }
    }

    public var statusLine: String? {
        switch card.state {
        case .open:             return openLine
        case .posting, .posted: return answeredLine
        case .answeredOnGithub: return ActCopy.perriAnswered(on: "GitHub", card.answered?.answer ?? .unknown, host: host)
        case .notPosted:
            let reason = ActCopy.perriNotPosted(card.notPosted, host: host)
            return isBatch ? ActCopy.perriBatchNotPosted(card.prs.count, reason: reason) : reason
        case .stale:            return ActCopy.perriStale
        case .left:             return ActCopy.perriLeft(host: host)
        case .unknown:          return ReasonPhrases.answerOn(host: host)
        }
    }

    private var openLine: String? {
        switch liveAttempt?.phase {
        case .sending:  return ActCopy.perriAnswerSending
        case .accepted: return liveAttempt?.answer == .leave ? ActCopy.perriLeft(host: host) : ActCopy.perriPosting
        case .answeredElsewhere(let by, let answer): return ActCopy.perriAnswered(on: by, answer, host: host)
        case .refused(let reason): return ActCopy.perriDecisionRefusal(reason, host: host, device: input.device)
        case .expired:  return ActCopy.approvalExpired
        case .authenticating, nil: break
        }
        // What changed is the offer itself, so its successor is where this has to be read.
        if input.attempt?.phase == .refused(.decisionChanged) {
            return ActCopy.perriDecisionRefusal(.decisionChanged, host: host, device: input.device)
        }
        return card.notPosted.flatMap { ActCopy.perriTryAgain($0, host: host) }
    }

    /// The decision is being posted, or was.
    private var answeredLine: String {
        let isPosted = card.state == .posted
        let answer = card.answered?.answer ?? .unknown
        let time = PerriCardTime.string(ms: card.answered?.atMs ?? 0, now: input.now, timeZone: input.timeZone)
        if showsAutoTag {
            if case .answeredElsewhere? = liveAttempt?.phase {
                return ActCopy.perriAnswered(on: host, answer, host: host, byAuto: true)
            }
            guard isPosted else { return ActCopy.perriPostingByAuto }
            return "\(ActCopy.perriPosted(answer)) by auto mode on \(host) · \(time)"
        }
        guard isMine else {
            let by = card.answered?.by.name ?? ""
            return ActCopy.perriAnswered(on: by.isEmpty ? host : by, answer, host: host)
        }
        guard isPosted else { return ActCopy.perriPosting }
        if isBatch { return "Approved \(card.prs.count) PRs from \(input.device)" }
        return "\(ActCopy.perriPosted(answer)) from \(input.device) · \(time)"
    }

    /// This phone gave the answer. Its Leave is not one: what is posted after that is the Mac's.
    private var isMine: Bool {
        if let attempt = liveAttempt, attempt.phase == .accepted, attempt.answer != .leave { return true }
        return card.answered?.by.kind == .device && card.answered?.by.name == input.device
    }
}

// MARK: - Which decisions are finished

/// Which answers are finished and need nothing from the operator. Both clients fold these into "Done (N)".
public enum PerriDecisionFold {
    public static func isDone(_ state: PerriDeviceDecisionState) -> Bool {
        switch state {
        case .posted, .answeredOnGithub, .stale: return true
        // `notPosted` failed and has to be seen, `left` still waits at the Mac, and an unknown one might too.
        case .open, .posting, .notPosted, .left, .unknown: return false
        }
    }

    /// The same rule for the wire's word, which the Mac decodes into its own type.
    public static func isDone(stateWord: String) -> Bool {
        PerriDeviceDecisionState(rawValue: stateWord).map { isDone($0) } ?? false
    }
}

extension PerriDecisionCardModel {
    /// Finished, with no answer of this phone's still unresolved.
    public var isDone: Bool {
        guard PerriDecisionFold.isDone(card.state) else { return false }
        switch liveAttempt?.phase {
        case .authenticating, .sending, .refused, .expired: return false
        case .accepted, .answeredElsewhere, nil: return true
        }
    }
}

// MARK: - Which decisions are listed

public enum PerriDecisionList {
    /// How long a decision that ended stays on the phone.
    static let keepEnded: TimeInterval = 24 * 60 * 60

    /// Open ones, the oldest offer first; then what is being posted; then what ended in the last day, in the
    /// Mac's order. Left ones, and PRs Perri passed over, are never listed.
    public static func shown(_ decisions: [PerriDeviceDecisionCard], updatedAtMs: Int64,
                             now: Date) -> [PerriDeviceDecisionCard] {
        let listed = decisions.filter { $0.state != .left && $0.recommendation != .skip }
        let open = listed.filter { $0.state == .open }.sorted { $0.offeredAtMs < $1.offeredAtMs }
        let posting = listed.filter { $0.state == .posting }
        let ended = listed.filter { card in
            guard card.state != .open, card.state != .posting else { return false }
            let endedAt = Date(timeIntervalSince1970: TimeInterval(card.answered?.atMs ?? updatedAtMs) / 1000)
            return now.timeIntervalSince(endedAt) < keepEnded
        }
        return open + posting + ended
    }
}

// MARK: - Times

/// A time on one of Perri's cards.
enum PerriCardTime {
    static func string(ms: Int64, now: Date, timeZone: TimeZone) -> String {
        string(Date(timeIntervalSince1970: TimeInterval(ms) / 1000), now: now, timeZone: timeZone)
    }

    /// "2:05 pm", or "Dec 28, 2:05 pm" for another day: a bare time would read as today's.
    static func string(_ date: Date, now: Date, timeZone: TimeZone) -> String {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = timeZone
        let formatter = DateFormatter()
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.timeZone = timeZone
        formatter.amSymbol = "am"
        formatter.pmSymbol = "pm"
        formatter.dateFormat = calendar.isDate(date, inSameDayAs: now) ? "h:mm a" : "MMM d, h:mm a"
        return formatter.string(from: date)
    }
}
