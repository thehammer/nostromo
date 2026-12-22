// NostromoKit — DecisionCardModel.swift
//
// What the decision card shows and may do, decided here so the view only draws it. One value per
// frame of the screen: the decision as the phone holds it (`DecisionCard`), where this phone's own
// answer stands (`DecisionProgress`), how the host said it ended (`DecisionEndingRecord`), and the tap the
// operator has not confirmed yet (`confirming`).
//
// The digest is of what the card DREW: the prompt, the detail and every choice exactly as this model
// holds them (the originals; the left-to-right marks added for display are not text of the decision
// and are not hashed). A decision with a hidden character never reaches a phone as answerable
// (`stays_on_host`), so the original and the drawn text read alike.

import Foundation

/// A decision as the phone holds it, from a `decision_request`.
public struct DecisionCard: Equatable {
    /// The host that owns the session, as a signed answer names it. For a decision of the primary's own
    /// sessions it is the primary's `Welcome.host`; nil when the primary has sent none (nothing can be signed).
    public let host: String?
    public let tag: String
    public let requestId: String
    public let prompt: String
    public let detail: String?
    public let choices: [DecisionChoice]
    public let deadlineMs: UInt64?
    public let youMayAnswer: Bool
    public let staysOnHost: DecisionStaysOnHost?

    /// The choice whose id is `id`, compared byte for byte (Swift's `==` treats "é" and "e" + accent as equal).
    public func choice(withId id: String) -> DecisionChoice? {
        choices.first { $0.id.utf8.elementsEqual(id.utf8) }
    }

    public init(host: String?, tag: String, requestId: String, prompt: String, detail: String?,
                choices: [DecisionChoice], deadlineMs: UInt64? = nil, youMayAnswer: Bool = false,
                staysOnHost: DecisionStaysOnHost? = nil) {
        self.host = host
        self.tag = tag
        self.requestId = requestId
        self.prompt = prompt
        self.detail = detail
        self.choices = choices
        self.deadlineMs = deadlineMs
        self.youMayAnswer = youMayAnswer
        self.staysOnHost = staysOnHost
    }
}

/// Names one decision to show: the host that owns its session (nil or empty for the primary's own) and
/// its request id.
public struct DecisionRef: Equatable, Identifiable {
    public let host: String?
    public let requestId: String
    public var id: String { Self.key(host: host, requestId: requestId) }

    /// The key one decision goes by in the stores (`DecisionActions.key` is the same rule).
    public nonisolated static func key(host: String?, requestId: String) -> String { "\(host ?? "")|\(requestId)" }

    public init(host: String?, requestId: String) {
        self.host = host
        self.requestId = requestId
    }
}

/// What the operator tapped on the card.
public enum DecisionSelection: Equatable {
    case choice(String)
    case dismiss

    var answer: DeviceDecideAnswer {
        switch self {
        case .choice(let id): return .choice(id)
        case .dismiss:        return .dismiss
        }
    }
}

/// Where this phone's own answer to a decision stands.
public enum DecisionProgress: Equatable {
    /// Face ID (or the passcode) is up.
    case authenticating
    /// Signed and sent: waiting for the host.
    case sent(DeviceDecideAnswer)
    /// The host applied it (`atMs` on the primary's clock).
    case answered(DeviceDecideAnswer, atMs: UInt64)
    /// Someone else answered first (`by`: a device's name or the host's; `atMs` on the primary's clock;
    /// `dismissed`: they dismissed it rather than chose).
    case answeredElsewhere(by: String, atMs: UInt64?, dismissed: Bool = false)
    /// The host (or this phone) refused it, with the daemon's word.
    case refused(ActRefusalReason?)
    /// Not sent within a minute of the signature.
    case expired
    /// It could not go out, so nothing was sent.
    case notSent(NotSentReason)

    public var isInFlight: Bool {
        switch self {
        case .authenticating, .sent: return true
        default: return false
        }
    }
}

/// How the host said a decision ended (`decision_resolved`), and when this phone heard it.
public struct DecisionEndingRecord: Equatable {
    public enum Kind: Equatable {
        case answered(byDevice: String?)
        case dismissed(byDevice: String?)
        case timedOut
        case cancelled
    }
    public let kind: Kind
    public let at: Date

    public init(kind: Kind, at: Date) {
        self.kind = kind
        self.at = at
    }

    /// From a `decision_resolved` frame's words. Anything but answered, dismissed and timeout is cancelled.
    public init(resolution: String, byDevice: String?, at: Date) {
        switch resolution {
        case "answered":  self.init(kind: .answered(byDevice: byDevice), at: at)
        case "dismissed": self.init(kind: .dismissed(byDevice: byDevice), at: at)
        case "timeout":   self.init(kind: .timedOut, at: at)
        default:          self.init(kind: .cancelled, at: at)
        }
    }
}

public struct DecisionCardModel {

    public enum State: Equatable {
        case open
        case confirming(DecisionSelection)
        case sending(DecisionSelection?)
        /// This device's answer was applied; the line reads "Answered from <this device> · <time>".
        case answered(DeviceDecideAnswer, at: Date?)
        case answeredElsewhere(by: String, at: Date?, dismissed: Bool)
        /// The host or this phone refused it; the phrase says why. Final for this answer.
        case refused(String)
        /// Nothing was sent (no link, no Act); the phrase says why. The card may be answered again.
        case notSent(String)
        case ended(DecisionEndingRecord)
    }

    /// More text than this (scalars, or lines) and the end of it must have been on screen before an answer.
    public static let longTextScalars = 280
    public static let longTextLines = 8
    /// The most choices this phone answers; more stay on the host (the daemon's own limit, checked again here).
    public static let maxChoices = 4

    /// Why the card cannot be answered here.
    public enum ReadOnlyReason: Equatable {
        case staysOnHost(DecisionStaysOnHost)
        case notOffered
        case needsAct
    }

    public let card: DecisionCard
    /// The agent class that asks (`FocusMeta.agentName`), when the phone knows it.
    public let agent: String?
    /// This device's own name, for "Answered from <this device>".
    public let deviceName: String
    public let state: State
    public let readOnlyReason: ReadOnlyReason?
    /// The primary's time now, in ms; the base of the time left.
    public let nowMs: UInt64
    /// Whether the card has been on screen long enough (and, for a long text, its end seen): set by the
    /// view from its `ReadToEndGate` through `gated(_:)`. Shut unless something opens it: nothing can be
    /// tapped (or signed, see `DecisionActions`) on a card whose gate nobody opened.
    public private(set) var gateOpen: Bool = false
    /// `ReasonPhrases`' clock text (default: the short time of day in the user's locale and zone).
    private let timeText: (Date) -> String
    private var notSentPhrase: String?

    /// - Parameters:
    ///   - canSendAnswers: this device holds Act and the primary takes decisions from devices.
    ///   - confirming: the tap the operator has made and not yet confirmed.
    public init(card: DecisionCard, agent: String?, deviceName: String, canSendAnswers: Bool,
                progress: DecisionProgress?, ending: DecisionEndingRecord?, confirming: DecisionSelection?,
                nowMs: UInt64, timeText: @escaping (Date) -> String = DecisionCardModel.defaultTimeText) {
        self.card = card
        self.agent = agent
        self.deviceName = deviceName
        self.nowMs = nowMs
        self.timeText = timeText
        if let why = card.staysOnHost ?? Self.phoneSideStay(card) {
            readOnlyReason = .staysOnHost(why)
        } else if !card.youMayAnswer {
            readOnlyReason = .notOffered
        } else if !canSendAnswers || card.host == nil {
            readOnlyReason = .needsAct
        } else {
            readOnlyReason = nil
        }
        state = Self.state(progress: progress, ending: ending, confirming: confirming, host: card.host)
        if case .notSent(let reason)? = progress { notSentPhrase = ReasonPhrases.decisionNotSent(reason, host: card.host) }
    }

    /// This card with the on-screen gate open or shut.
    public func gated(_ open: Bool) -> DecisionCardModel {
        var copy = self
        copy.gateOpen = open
        return copy
    }

    /// Whether the card's text is long enough that its end must have been seen before it can be answered.
    public var requiresEndSeen: Bool {
        let texts = Self.texts(of: card)
        let scalars = texts.reduce(0) { $0 + $1.unicodeScalars.filter { $0 != "\n" }.count }
        let lines = texts.reduce(0) { $0 + $1.split(separator: "\n", omittingEmptySubsequences: false).count }
        return scalars > Self.longTextScalars || lines > Self.longTextLines
    }

    /// Whether the gate is open for this card at `now`: shown for a moment, and for a long text its end seen.
    /// A different card (digest) starts again.
    public func isGateOpen(in gate: ReadToEndGate, at now: ContinuousClock.Instant) -> Bool {
        gate.hasBeenShownLongEnough(digest: localDigest, at: now)
            && (!requiresEndSeen || gate.isRead(digest: localDigest, at: now))
    }

    public static func defaultTimeText(_ date: Date) -> String {
        date.formatted(date: .omitted, time: .shortened)
    }

    // MARK: - What is drawn

    /// The text of the decision as drawn: the question, then the detail, then each choice.
    public var prompt: String { card.prompt }
    public var detail: String? { card.detail.flatMap { $0.isEmpty ? nil : $0 } }

    public struct DrawnChoice: Equatable, Identifiable {
        public let id: String
        /// The label forced left to right, as the row draws it.
        public let label: String
        public let detail: String?
    }

    public var choices: [DrawnChoice] {
        card.choices.map {
            DrawnChoice(id: $0.id, label: ApprovalBidi.forced($0.label),
                        detail: $0.detail.flatMap { $0.isEmpty ? nil : ApprovalBidi.forced($0) })
        }
    }

    /// The agent and host, as the header names them.
    public var header: String {
        let who = agent.flatMap { $0.isEmpty ? nil : $0 } ?? "A session"
        guard let host = ReasonPhrases.hostText(card.host) else { return who }
        return "\(who) on \(host)"
    }

    /// The digest of this card as drawn: what a signed answer covers.
    public var localDigest: String {
        DecisionCardDigest.digest(requestId: card.requestId, deadlineMs: card.deadlineMs, prompt: card.prompt,
                                  detail: card.detail, choices: card.choices)
    }

    // MARK: - Time left

    /// "5 min left", "40 s left", "Timed out"; nil when the decision has no deadline.
    public var timeLeft: String? {
        guard let deadline = card.deadlineMs else { return nil }
        guard deadline > nowMs else { return "Timed out" }
        let seconds = Int((deadline - nowMs + 999) / 1_000)
        if seconds < 60 { return "\(seconds) s left" }
        let minutes = (seconds + 59) / 60
        if minutes < 60 { return "\(minutes) min left" }
        return minutes % 60 == 0 ? "\(minutes / 60) h left" : "\(minutes / 60) h \(minutes % 60) min left"
    }

    // MARK: - What it may do

    /// "Answer it on <host>" for a card that cannot be answered here.
    public var answerOnLine: String? {
        readOnlyReason == nil ? nil : ReasonPhrases.answerOn(host: card.host)
    }

    /// The one line saying why a read-only card is read-only.
    public var readOnlyReasonLine: String? {
        switch readOnlyReason {
        case .staysOnHost(let why)?: return ReasonPhrases.decisionStays(why)
        case .notOffered?:           return ReasonPhrases.decisionNotOffered
        case .needsAct?:             return ReasonPhrases.decisionNeedsAct
        case nil:                    return nil
        }
    }

    /// Whether the card could be answered from this phone now: not read-only, not past its deadline (the
    /// primary's clock as `nowMs` carries it), and in a state that takes an answer.
    public var isAnswerable: Bool {
        guard readOnlyReason == nil else { return false }
        if let deadline = card.deadlineMs, nowMs >= deadline { return false }
        switch state {
        case .open, .confirming, .notSent: return true
        default: return false
        }
    }

    /// Whether a row or Send may be tapped now: answerable, and the on-screen gate open.
    public var canTap: Bool { isAnswerable && gateOpen }

    /// Why the last send did not go out, while the card can be tried again (a new tap on a choice clears it).
    public var failureLine: String? {
        switch state {
        case .notSent(let phrase): return phrase
        case .confirming:          return notSentPhrase
        default:                   return nil
        }
    }

    /// The confirm line for a tapped row: the exact label and the host.
    public func confirmLine(for selection: DecisionSelection) -> String? {
        switch selection {
        case .dismiss:
            return ReasonPhrases.decisionConfirmDismiss(host: card.host)
        case .choice(let id):
            guard let choice = card.choice(withId: id) else { return nil }
            return ReasonPhrases.decisionConfirm(label: choice.label, host: card.host)
        }
    }

    /// The system prompt of the Face ID sheet for `selection`.
    public func faceIDReason(for selection: DecisionSelection) -> String? {
        switch selection {
        case .dismiss:
            return ReasonPhrases.decisionFaceID(label: nil, host: card.host)
        case .choice(let id):
            guard let choice = card.choice(withId: id) else { return nil }
            return ReasonPhrases.decisionFaceID(label: choice.label, host: card.host)
        }
    }

    /// The line a resolved card ends with, or the phrase of a refusal; nil while it is open.
    public var statusLine: String? {
        switch state {
        case .open, .confirming:        return nil
        case .sending:                  return ReasonPhrases.decisionSending
        case .answered(let answer, let at):
            return Self.fromLine(answer, device: deviceName, at: at, timeText: timeText)
        case .answeredElsewhere(let by, let at, let dismissed):
            if by == card.host {
                return dismissed ? ReasonPhrases.dismissedOnHost(card.host) : ReasonPhrases.answeredOnHost(card.host)
            }
            return Self.fromLine(dismissed ? .dismiss : .choice(""), device: by, at: at, timeText: timeText)
        case .refused(let phrase), .notSent(let phrase):
            return phrase
        case .ended(let record):        return endedLine(record)
        }
    }

    /// Whether the card is finished: nothing more can be tapped and the line says how it ended.
    public var isResolved: Bool {
        switch state {
        case .answered, .answeredElsewhere, .refused, .ended: return true
        default: return false
        }
    }

    // MARK: - Private

    private static func state(progress: DecisionProgress?, ending: DecisionEndingRecord?,
                              confirming: DecisionSelection?, host: String?) -> State {
        // This phone's own applied answer is the one thing the host's ending cannot improve on.
        if case .answered(let answer, let ms)? = progress { return .answered(answer, at: date(ms)) }
        if let ending { return .ended(ending) }
        switch progress {
        case nil:
            return confirming.map(State.confirming) ?? .open
        case .authenticating?:
            return .sending(confirming)
        case .sent(let answer)?:
            return .sending(answer.selection)
        case .answered?:
            return .open
        case .answeredElsewhere(let by, let ms, let dismissed)?:
            return .answeredElsewhere(by: by, at: date(ms), dismissed: dismissed)
        case .refused(let reason)?:
            return .refused(ReasonPhrases.decisionRefusal(reason, host: host))
        case .expired?:
            return .refused(ReasonPhrases.decisionExpired)
        case .notSent(let reason)?:
            // Nothing is final here: "No connection" and "may have reached" both leave the card answerable.
            // A new tap on a choice (or Dismiss) goes to confirming, the failure line stays as a note, and a
            // send goes out again. Sending again is safe even when the first may have arrived: the host's
            // replay returns the first result, it never applies a second answer.
            return confirming.map(State.confirming) ?? .notSent(ReasonPhrases.decisionNotSent(reason, host: host))
        }
    }

    private static func texts(of card: DecisionCard) -> [String] {
        [card.prompt] + (card.detail.map { [$0] } ?? [])
            + card.choices.flatMap { [$0.label] + ($0.detail.map { [$0] } ?? []) }
    }

    /// Reasons the phone finds on its own for keeping a card on the host, as a second line of defence behind
    /// the daemon's `stays_on_host`: more than 4 choices; a hidden or control character in any text (the
    /// approval card's scan; a tab is allowed, as there); a choice id with a control character; two choices
    /// whose ids are the same text up to canonical equivalence (a tap could not say which one was meant).
    private static func phoneSideStay(_ card: DecisionCard) -> DecisionStaysOnHost? {
        if card.choices.count > maxChoices { return .tooManyChoices }
        let hidden = texts(of: card).contains { text in
            ApprovalDisplayModel.contextRuns(for: text).contains {
                $0.kind == .invisible && !($0.codePoint.map(ApprovalCardModel.uncountedCodePoints.contains) ?? false)
            }
        }
        if hidden || card.choices.contains(where: { $0.id.unicodeScalars.contains { $0.properties.generalCategory == .control } }) {
            return .hiddenCharacters
        }
        let ids = card.choices.map(\.id)
        for (i, a) in ids.enumerated() where ids[(i + 1)...].contains(where: { $0 == a }) { return .unknown }
        return nil
    }

    private static func date(_ ms: UInt64?) -> Date? {
        ms.map { Date(timeIntervalSince1970: TimeInterval($0) / 1_000) }
    }

    private static func fromLine(_ answer: DeviceDecideAnswer, device: String, at: Date?,
                                 timeText: (Date) -> String) -> String {
        let time = at.map(timeText)
        switch (answer, time) {
        case (.dismiss, let time?): return ReasonPhrases.dismissedFrom(device: device, time: time)
        case (.dismiss, nil):       return "Dismissed from \(device)"
        case (.choice, let time?):  return ReasonPhrases.answeredFrom(device: device, time: time)
        case (.choice, nil):        return "Answered from \(device)"
        }
    }

    private func endedLine(_ record: DecisionEndingRecord) -> String {
        switch record.kind {
        case .answered(let device):
            guard let device else { return ReasonPhrases.answeredOnHost(card.host) }
            return ReasonPhrases.answeredFrom(device: device, time: timeText(record.at))
        case .dismissed(let device):
            guard let device else { return ReasonPhrases.dismissedOnHost(card.host) }
            return ReasonPhrases.dismissedFrom(device: device, time: timeText(record.at))
        case .timedOut:  return ReasonPhrases.decisionTimedOut(host: card.host)
        case .cancelled: return ReasonPhrases.decisionCancelled(host: card.host)
        }
    }
}

extension DeviceDecideAnswer {
    var selection: DecisionSelection {
        switch self {
        case .choice(let id): return .choice(id)
        case .dismiss:        return .dismiss
        }
    }
}
