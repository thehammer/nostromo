// NostromoKit — ReasonPhrases.swift
//
// The fixed phrases a satellite ("work") host's row may show, and the only words such a row has
// (Q8, PRD AC53). They are the same words the lock-screen push uses: `ReasonPhrasesTests` asserts
// these tables equal `tests/fixtures/push-vocab/reason_phrases.json`, and W13's `vocab.rs` asserts
// the same file, so the app and the lock screen cannot drift.
//
// Nothing here takes free text. A title, a question, a branch or a repository is not a parameter
// of any function in this file.

import Foundation

public enum ReasonPhrases {
    /// Anything the table does not know.
    public static let defaultReason = "needs you"

    /// `paused_reason` -> phrase.
    public static let pausedReason: [String: String] = [
        "user": "asked a question",
        "adherence_blocked": "blocked after review",
        "operator_hold": "held after a failure",
        "cost_cap": "paused at its spend cap",
    ]

    /// `activity` -> phrase.
    public static let activity: [String: String] = [
        "pipeline_blocked": "pipeline blocked",
    ]

    /// `agent_class` -> name; anything else is `agentFallback`.
    public static let agents: [String: String] = [
        "mother": "Mother", "perri": "Perri", "fred": "Fred", "teri": "Teri", "claudia": "Claudia",
    ]
    public static let agentFallback = "A session"

    /// Why a Mother job needs the operator: the paused reason first, then the activity.
    public static func reason(pausedReason paused: String?, activity act: String?) -> String {
        if let paused, let phrase = pausedReason[paused] { return phrase }
        if let act, let phrase = activity[act] { return phrase }
        return defaultReason
    }

    /// The agent's name from the fixed set, or *A session*.
    public static func agent(_ agentName: String?) -> String {
        guard let agentName else { return agentFallback }
        return agents[agentName.lowercased()] ?? agentFallback
    }

    /// The 8-hex suffix of a Mother job id (`YYYYMMDDTHHMMSSZ-xxxxxxxx`), or `nil` if it has none.
    public static func jobRef(_ id: String) -> String? {
        let suffix = String(id.split(separator: "-", omittingEmptySubsequences: false).last ?? "")
        let hex = Set("0123456789abcdef")
        return suffix.count == 8 && suffix.allSatisfy(hex.contains) ? suffix : nil
    }

    /// `Job 3f9a1c2e · asked a question`; `A job asked a question` when the id has no valid ref.
    /// `status` is the fixed phrase after the dot: a reason when the job needs the operator, else
    /// its state word.
    public static func jobLine(id: String, status: String) -> String {
        guard let ref = jobRef(id) else { return "A job \(status)" }
        return "Job \(ref) · \(status)"
    }

    /// `PR #4821 · small change · 3 waiting`; no size phrase when unknown.
    public static func prLine(number: Int, sizeChangedLines: Int?, waiting: Int) -> String {
        var parts = ["PR #\(number)"]
        if let lines = sizeChangedLines {
            let size = lines < 50 ? "small" : (lines <= 400 ? "medium" : "large")
            parts.append("\(size) change")
        }
        parts.append("\(waiting) waiting")
        return parts.joined(separator: " · ")
    }

    /// `Perri · running`: the agent from the fixed set (or *A session*) and its state word.
    public static func sessionLine(agentName: String?, state: String) -> String {
        "\(agent(agentName)) · \(state)"
    }

    /// A held decision with no question text of its own: the fixed `asked a question` phrase.
    public static var decisionLine: String { "\(agentFallback) \(pausedReason["user"] ?? defaultReason)" }

    /// A focus holding `count` permission requests: a number and fixed words, nothing else.
    public static func approvalLine(count: Int) -> String {
        "\(agentFallback) has \(count) \(count == 1 ? "request" : "requests") waiting"
    }

    /// A focus's words on the Sessions tab and the Queue's approval row: `Waiting for approval`, or a count.
    public static func waitingForApproval(count: Int) -> String {
        count == 1 ? "Waiting for approval" : "\(count) approvals waiting"
    }

    /// A session's row on the Sessions tab while it holds an `ask_decision` for the operator.
    public static let decisionWaiting = "Decision waiting"

    /// A work host's approval row: no focus is named, only the host.
    public static func sessionOnHostWaiting(host: String, count: Int) -> String {
        count == 1 ? "A session on \(host) is waiting for approval" : "A session on \(host) has \(count) approvals waiting"
    }

    /// The longest host name a sentence will carry (the push state's own limit); a longer one is not drawn.
    public static let maxHostNameLength = 64

    /// What a row says when only a Mac can answer it. `host` is the display name of the host the phone
    /// KNOWS holds the item (the row's own host, as the Sessions list names it); nil, empty or too long
    /// (an old cached item, a push naming no host) says "your Mac". Never a guess, never the paired
    /// host by default. The name is drawn as plain text, forced left to right.
    public static func answerOn(host: String?) -> String {
        guard let name = hostText(host) else { return answerOnYourMac }
        return "Answer it on \(name)"
    }

    /// A host name as a sentence carries it: forced left to right, with control and format characters
    /// (bidi marks and overrides among them) dropped so a name cannot close the override it is wrapped
    /// in. nil for no name, an empty one or one over `maxHostNameLength`.
    public static func hostText(_ host: String?) -> String? {
        plainHostName(host).map(ApprovalBidi.forced)
    }

    /// `hostText` without the override marks, for a system prompt that draws plain text.
    static func plainHostName(_ host: String?) -> String? {
        guard let host, host.count <= maxHostNameLength else { return nil }
        let name = String(String.UnicodeScalarView(host.unicodeScalars.filter {
            $0.properties.generalCategory != .control && $0.properties.generalCategory != .format
        }))
        return name.isEmpty ? nil : name
    }

    /// `answerOn(host:)` for an item whose `host` is the machine's own name (a push, a Mother job): the
    /// PRIMARY has no Mac app of its own to name, so when `host` is the primary (`primaryAddress` is the
    /// address the phone reaches it at: the same name, or its first DNS label, ignoring case) the phrase
    /// stays "Answer it on your Mac". Any other host is named. An address that is an IP says nothing
    /// about names, so it matches only exactly.
    public static func answerOn(host: String?, primaryAddress: String?) -> String {
        guard let host, let address = primaryAddress?.lowercased(), !address.isEmpty else { return answerOn(host: host) }
        let name = host.lowercased()
        let isIPAddress = address.allSatisfy { $0.isNumber || $0 == "." || $0 == ":" }
        let label = isIPAddress ? address : String(address.prefix { $0 != "." })
        return name == address || name == label ? answerOnYourMac : answerOn(host: host)
    }

    /// The sentence for a host that is not known.
    public static let answerOnYourMac = "Answer it on your Mac"

    /// The card's closing line for a row whose content stays on its host.
    public static func detailsStayOn(_ host: String) -> String { "Details stay on \(host)." }
}

// MARK: - Decisions answered from the phone

extension ReasonPhrases {

    /// The host in a decision sentence: its name, or "your Mac" when the phone does not know it.
    private static func decisionHost(_ host: String?) -> String { hostText(host) ?? "your Mac" }

    /// The one line under "Answer it on <host>" for a decision whose content stays on its host.
    public static func decisionStays(_ why: DecisionStaysOnHost) -> String {
        switch why {
        case .tooManyChoices:    return "More than 4 choices"
        case .hiddenCharacters:  return "Hidden characters in the text"
        case .tooLong:           return "Too long for this device"
        case .unknown:           return "This one can't be answered on this device"
        }
    }

    /// Read-only because the primary did not say this device may answer (`you_may_answer` is false).
    public static let decisionNotOffered = "This device can't answer this one"
    /// Read-only because this device does not hold Act, or the primary does not take decisions from devices.
    public static let decisionNeedsAct = "This device can't send answers"

    /// The confirm line under a tapped choice: the exact label (forced left to right) and the host.
    public static func decisionConfirm(label: String, host: String?) -> String {
        "Send '\(ApprovalBidi.forced(label))' to the session on \(decisionHost(host))?"
    }
    public static func decisionConfirmDismiss(host: String?) -> String {
        "Send Dismiss to the session on \(decisionHost(host))?"
    }
    /// The system prompt of the Face ID sheet: the same words as the confirm line, with no override marks.
    public static func decisionFaceID(label: String?, host: String?) -> String {
        let place = plainHostName(host) ?? "your Mac"
        guard let label else { return "Send Dismiss to the session on \(place)" }
        return "Send '\(label)' to the session on \(place)"
    }

    public static let decisionSending = "Sending…"
    public static let decisionChanged = "This decision changed: look again"
    public static let decisionExpired = "Expired: not sent within 1 minute"
    public static let decisionNoLongerWaiting = "This decision is no longer waiting"
    public static let decisionRevoked = "Revoked on this device"
    public static let decisionNoConnection = "No connection"
    /// Shown while the card's answers are held back for a moment after it appears.
    public static let decisionReadFirst = "Answers unlock in a moment"
    /// The same for a long text: its end has to be on screen first.
    public static let decisionReadToEnd = "Scroll to the end to answer"

    public static func answeredFrom(device: String, time: String) -> String {
        "Answered from \(device) · \(time)"
    }
    public static func dismissedFrom(device: String, time: String) -> String {
        "Dismissed from \(device) · \(time)"
    }
    public static func answeredOnHost(_ host: String?) -> String { "Answered on \(decisionHost(host))" }
    public static func dismissedOnHost(_ host: String?) -> String { "Dismissed on \(decisionHost(host))" }
    public static func decisionTimedOut(host: String?) -> String { "Timed out on \(decisionHost(host))" }
    public static func decisionCancelled(host: String?) -> String { "Cancelled on \(decisionHost(host))" }
    public static func decisionsOff(host: String?) -> String { "Answers from devices are off on \(decisionHost(host))" }
    public static func decisionStaysOn(host: String?) -> String { "Answer it on \(decisionHost(host))" }
    public static func decisionClockOff(host: String?) -> String {
        "This device's clock is out of step with \(decisionHost(host)). Check the date and time."
    }
    public static func decisionNotAccepted(host: String?) -> String {
        "This device is not accepted on \(decisionHost(host))"
    }
    public static func decisionCouldNotDeliver(host: String?) -> String {
        "\(decisionHost(host)) could not deliver it"
    }

    /// Why nothing was sent.
    public static func decisionNotSent(_ reason: NotSentReason, host: String?) -> String {
        switch reason {
        case .noConnection:     return decisionNoConnection
        case .revoked:          return decisionRevoked
        case .expired:          return decisionExpired
        case .hostUnreachable:  return "\(decisionHost(host)) is not reachable"
        default:                return decisionCouldNotDeliver(host: host)
        }
    }

    /// What a refusal of a decision answer says. No raw reason word reaches the screen.
    public static func decisionRefusal(_ reason: ActRefusalReason?, host: String?) -> String {
        switch reason {
        case .decisionsOff:             return decisionsOff(host: host)
        case .requestChanged:           return decisionChanged
        case .timedOut:                 return decisionTimedOut(host: host)
        case .expired:                  return decisionExpired
        case .clockSkew:                return decisionClockOff(host: host)
        case .notPending:               return decisionNoLongerWaiting
        case .notAnswerable, .focusClosed, .egressMetadata:
            return decisionStaysOn(host: host)
        case .notAccepted, .badProof:   return decisionNotAccepted(host: host)
        case .revoked, .notAct:         return decisionRevoked
        case .hostUnreachable:          return "\(decisionHost(host)) is not reachable"
        case .rateLimited:              return "Too many answers, wait a moment"
        default:                        return decisionCouldNotDeliver(host: host)
        }
    }
}
