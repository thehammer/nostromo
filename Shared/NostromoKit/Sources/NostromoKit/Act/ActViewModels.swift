#if !os(tvOS)
// Not compiled for tvOS: the Apple TV is read-only (no Secure Enclave key, no push, no state-changing sender).
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
// NostromoKit — ActViewModels.swift
//
// What the iPhone and iPad's Act views decide, as pure functions of Kit state, so `swift test` can
// pin every rule without a simulator: the message box's counter, notes and Send state; what stands
// in the box's place when the device may not send; what a question card shows and whether its
// choices may be tapped; which outgoing messages are drawn and which controls a Not sent one has;
// and the grant sheet's words and states. The views only draw what these say.

import Foundation

// MARK: - The message box

public enum ComposerRules {
    /// The counter shows from here to the limit.
    public static let counterFrom = 7_000

    public static func scalarCount(_ text: String) -> Int { text.unicodeScalars.count }

    /// "7000 / 8000" near the limit, nil otherwise.
    @MainActor
    public static func counterText(for text: String) -> String? {
        let count = scalarCount(text)
        guard count >= counterFrom else { return nil }
        return "\(count) / \(HostedChatActions.maxScalars)"
    }

    /// The note under the box: a slash command stays on the host; too long cannot be sent.
    @MainActor
    public static func note(for text: String, host: String) -> String? {
        switch HostedChatActions.problem(with: text) {
        case .slashCommand?: return ActCopy.slashCommandsStay(host)
        case .tooLong?:      return ActCopy.tooLong
        default:             return nil
        }
    }

    /// Whether the text alone may be sent: the Kit's own rule for it.
    @MainActor
    public static func canSend(_ text: String) -> Bool { HostedChatActions.problem(with: text) == nil }

    /// Whether Send (and ⌘Return) may act: the text is sendable (or blank, with pictures in the tray:
    /// the message is then only the pictures), no send of this box is already unlocking, signing or
    /// going out, and the Face ID prompt is not up. Text that is not blank must be sendable on its own.
    /// Pictures that can no longer go (`picturesSendable` false: the host stopped taking them, or
    /// they no longer fit its limits) keep Send off until he removes them. `sourceLine` is the line
    /// the pictures add (`HostedChatActions.sourceHostLine`): it counts toward the text limit.
    @MainActor
    public static func sendEnabled(draft: String, hasImages: Bool, picturesSendable: Bool, sendInFlight: Bool,
                                   unlocking: Bool, sourceLine: String?) -> Bool {
        guard !sendInFlight, !unlocking else { return false }
        if hasImages && !picturesSendable { return false }
        return canSend(HostedChatActions.outgoingText(typed: draft, hasPictures: hasImages, sourceLine: sourceLine))
    }
}

/// Whether a chat offers pictures at all. "This screen" captures the whole window, so it must never
/// be offered where a work host's content could be in it; the rule says so by name rather than
/// leaning on a work host never sending the gate's `images`.
public enum PictureRules {
    /// True only when the chat's host is personal (`nil`, a host never heard from, counts as work)
    /// AND pictures may be attached now.
    public static func offersAttach(hostEgress: HostEgress?, attach: HostedChatActions.AttachAvailability) -> Bool {
        hostEgress == .personal && attach == .ok
    }
}

// MARK: - Pictures

/// "1 picture", "2 pictures".
public enum PictureCountText {
    public static func text(_ count: Int) -> String { count == 1 ? "1 picture" : "\(count) pictures" }
}

/// The words of the tray and of a message's pictures, for the eye and for VoiceOver.
public enum ImageTrayWords {
    /// The tray shows its total only past 80 % of the cap: "1.3 MB of 1.5 MB". Nil below.
    public static func total(bytes: Int, limits: DeviceImageLimits) -> String? {
        guard limits.maxTotalBytes > 0, Double(bytes) > 0.8 * Double(limits.maxTotalBytes) else { return nil }
        return "\(megabytes(bytes)) MB of \(megabytes(limits.maxTotalBytes)) MB"
    }

    /// Under a picture shrunk past reading (`PreparedImage.isTooNarrowToRead`).
    public static let tooNarrow = "Too narrow to read after shrinking"

    /// "Picture 1 of 2, screen capture" (or "from Photos", "pasted"), and ", too narrow to read after
    /// shrinking" when it is. `index` is 0-based.
    public static func itemLabel(index: Int, count: Int, source: ImageSource, tooNarrow: Bool = false) -> String {
        "Picture \(index + 1) of \(count), \(sourceWords(source))" + (tooNarrow ? ", too narrow to read after shrinking" : "")
    }

    /// "Remove picture 1". `index` is 0-based.
    public static func removeLabel(index: Int) -> String { "Remove picture \(index + 1)" }

    /// "Message with 2 pictures, Delivered".
    public static func rowLabel(count: Int, status: String) -> String {
        "Message with \(PictureCountText.text(count)), \(status)"
    }

    private static func sourceWords(_ source: ImageSource) -> String {
        switch source {
        case .appScreen: return "screen capture"
        case .photo:     return "from Photos"
        case .pasted:    return "pasted"
        }
    }

    private static func megabytes(_ bytes: Int) -> String {
        String(format: "%.1f", Double(bytes) / 1_048_576)
    }
}

/// What stands in the box's place when the device may not send: nil when it may (or for View,
/// which shows nothing). Each state has its own words.
public enum ComposerNotice {
    public static func text(for availability: SendAvailability, phase: HostedChatStore.Phase,
                            deviceName: String, host: String, actDisabledReason: String?,
                            mismatch: Bool, primaryServesAct: Bool) -> String? {
        switch availability {
        case .ok, .watch:   return nil
        case .notAccepted:  return ActCopy.notAccepted(host: host, device: deviceName)
        case .focusClosed:  return ActCopy.focusClosed
        case .noAct:
            if mismatch { return ActCopy.anotherDeviceConfirmed }
            if let actDisabledReason { return actDisabledReason }
            return ActCopy.sendingNotAvailable(device: deviceName)
        case .notCurrent:
            switch phase {
            case .loading, .live:  return ActCopy.loading
            case .staysOnHost:     return ReasonPhrases.answerOn(host: host)
            case .notCurrent(let reason):
                switch reason {
                case .noConnection:    return ActCopy.noConnection
                case .hostUnreachable: return ActCopy.hostUnreachable(host)
                case .noAnswer:        return HostedChatCopy.noAnswer(host)
                case .busy:            return HostedChatCopy.busy(host)
                }
            }
        }
    }
}

// MARK: - Question cards

/// What a hosted question card shows (PRD A8, A15).
public enum HostedQuestionDisplay: Equatable {
    /// Open and answerable by this device: the choices can be tapped.
    case interactive
    /// An answer of this device is on its way.
    case sending
    /// "Answered on <surface>: <choice>": taps do nothing.
    case answered(String)
    /// "Answer it on <host>": taps do nothing (View-tier device, multi-question or multi-select).
    case answerOnHost(String)
    /// This device's answer was refused: the reason; the choices can be tapped again.
    case failed(String)
    /// A held question that ended with no answer: nothing to tap, nothing to say.
    case closed

    /// `inFlight`: an answer of this card is unlocking, signing or waiting (`answerInFlight`).
    public static func resolve(state: QuestionState?, progress: ControlProgress?, canAnswer: Bool,
                               multiSelect: Bool, host: String, device: String,
                               inFlight: Bool = false) -> HostedQuestionDisplay {
        let onHost = ReasonPhrases.answerOn(host: host)
        if multiSelect { return .answerOnHost(onHost) }
        switch state {
        case .answered(let by, let choice)?:
            return .answered(answeredText(by: by, choice: choice))
        case .closed?:
            return .closed
        case .open(answerable: true)?:
            guard canAnswer else { return .answerOnHost(onHost) }
            if inFlight { return .sending }
            switch progress?.state {
            case .sending?:
                return .sending
            case .answered(let by, let choice)?, .answeredElsewhere(let by, let choice)?:
                return .answered(answeredText(by: by, choice: choice))
            case .failed(let reason)?:
                return .failed(ActCopy.text(for: reason, host: host, device: device))
            default:
                return .interactive
            }
        case .open(answerable: false)?, .unknown?, nil:
            return .answerOnHost(onHost)
        }
    }

    /// The recommended choice: its label ends "(Recommended)".
    public static func isRecommended(_ option: DaemonAskOption) -> Bool {
        option.label.trimmingCharacters(in: .whitespaces).hasSuffix("(Recommended)")
    }

    /// Whether the choices may be tapped: open for this device, and no Face ID prompt is up.
    public static func tappable(_ display: HostedQuestionDisplay, unlocking: Bool) -> Bool {
        guard !unlocking else { return false }
        switch display {
        case .interactive, .failed:                         return true
        case .sending, .answered, .answerOnHost, .closed:   return false
        }
    }

    /// "Answered on <surface>: <choice>"; with no choice named, "Answered on <surface>" (no colon).
    private static func answeredText(by surface: String, choice: String?) -> String {
        guard let choice, !choice.isEmpty else { return "Answered on \(surface)" }
        return HostedChatCopy.answered(on: surface, choice: choice)
    }
}

// MARK: - Outgoing messages

/// Which turn of the host's transcript a sent message became. Text only, compared the way the host
/// stores it (a message with pictures reaches the transcript trimmed), and a message with pictures
/// also needs the turn's picture count: two messages with the same text and different pictures
/// pair with their own turns.
enum OutgoingPairing {
    /// Delivered, or "may have reached" (it did, once its turn shows).
    static func mayPair(_ message: OutgoingMessage) -> Bool {
        message.state == .delivered || message.state == .notSent(.mayHaveReached)
    }

    /// The messages a turn answers: its typed parts when merged, else its one text.
    static func parts(of turn: DaemonTurn) -> [String] {
        turn.userParts.count >= 2 ? turn.userParts : [turn.userInput]
    }

    static func matches(_ message: OutgoingMessage, part: Int, of turn: DaemonTurn) -> Bool {
        let parts = parts(of: turn)
        guard parts.indices.contains(part), normalised(parts[part]) == normalised(message.text) else { return false }
        // A merged turn's count is the sum over its parts, which cannot be split.
        return parts.count >= 2 ? turn.imageCount >= message.images.count : turn.imageCount == message.images.count
    }

    private static func normalised(_ text: String) -> String {
        text.trimmingCharacters(in: .whitespacesAndNewlines)
    }
}

public enum OutgoingRow {
    /// The messages to draw: a delivered one is dropped once the host's transcript shows the turn it
    /// became (same text, sent from a device of this name), so a message is never on screen twice.
    public static func visible(_ messages: [OutgoingMessage], turns: [DaemonTurn], deviceName: String) -> [OutgoingMessage] {
        messages.filter { message in
            guard OutgoingPairing.mayPair(message) else { return true }
            return !turns.contains { turn in
                turn.sentFrom?.deviceName == deviceName
                    && OutgoingPairing.parts(of: turn).indices.contains { OutgoingPairing.matches(message, part: $0, of: turn) }
            }
        }
    }

    /// Which controls a message's status line has.
    public struct Controls: Equatable {
        /// Retry would do something (the Kit says so).
        public let showsRetry: Bool
        /// Copy puts the text on the pasteboard: the only way back to the text of a message that may
        /// have reached the host.
        public let showsCopy: Bool
        /// Dismiss discards the text for good, so it asks first.
        public let dismissNeedsConfirmation: Bool
    }

    /// Only a Not sent message has controls. `canRetry` is `HostedChatActions.canRetry`.
    public static func controls(for message: OutgoingMessage, canRetry: Bool) -> Controls {
        guard case .notSent(let reason) = message.state else {
            return Controls(showsRetry: false, showsCopy: false, dismissNeedsConfirmation: false)
        }
        return Controls(showsRetry: canRetry, showsCopy: true, dismissNeedsConfirmation: reason == .mayHaveReached)
    }
}

// MARK: - The grant sheet

/// The words of the grant, for the sheet and for Settings.
public enum ActGrantCopy {
    public static func title(device: String) -> String { "Allow this \(device) to send to sessions?" }
    public static let allow = "Allow"
    public static let notNow = "Not now"
    public static let done = "Done"
    public static let withdraw = "Withdraw"
    public static func withdrawTitle(device: String) -> String { "Withdraw sending from this \(device)?" }
    public static let withdrawMessage = "This device's key is deleted and sending stops. To send again, allow it again from your Mac."
    public static let lapsedNow = "This request has lapsed. Ask again on your Mac."
    public static let fingerprintLater = "A new key is made on this device when you allow. Its fingerprint appears here; check that it matches on your Mac."
    public static let newKeyWillBeMade = "A new key will be made when you allow, replacing the key this device has now. Its fingerprint appears here; check that it matches on your Mac."
    public static let waitingForMac = "Waiting for your Mac to accept this key. Check that it shows the same fingerprint."
    public static let cancelled = "Not confirmed."
    public static let couldNotConfirm = "Could not confirm. Try again."

    public static func countdown(_ remaining: TimeInterval) -> String {
        let seconds = max(0, Int(remaining.rounded(.up)))
        return String(format: "Expires in %d:%02d", seconds / 60, seconds % 60)
    }

    public static func tier(_ tier: ActTier) -> String { tier == .act ? "Act" : "View" }

    /// The plain sentence for an alert.
    public static func alert(_ alert: DeviceActStore.Alert) -> String {
        switch alert {
        case .contested:   return ActCopy.grantContested
        case .lapsed:      return ActCopy.grantLapsed
        case .keyMismatch: return ActCopy.anotherDeviceConfirmed
        }
    }

    public static func outcome(_ outcome: DeviceActStore.ConfirmOutcome) -> String? {
        switch outcome {
        case .sent:             return waitingForMac
        case .cancelled:        return cancelled
        case .expired:          return lapsedNow
        case .noOffer, .failed: return couldNotConfirm
        }
    }
}

/// What the grant sheet shows and which buttons it has, from how the last Allow went. The sheet
/// stays up after Allow, with the NEW key's fingerprint, until the operator taps Done; before Allow
/// it never shows a fingerprint (an existing key is about to be replaced, so its fingerprint is not
/// the one to compare).
public struct ActGrantSheetModel: Equatable {
    public enum Phase: Equatable {
        case beforeAllow
        case working
        case sent
        case failed(String)
    }

    public let phase: Phase
    private let outcome: DeviceActStore.ConfirmOutcome?
    private let hadExistingKey: Bool
    private let newFingerprint: String?

    /// `newFingerprint`: the fingerprint of the key `confirm` made (`DeviceActStore.keyFingerprint`).
    public init(outcome: DeviceActStore.ConfirmOutcome?, working: Bool, hadExistingKey: Bool, newFingerprint: String?) {
        self.outcome = outcome
        self.hadExistingKey = hadExistingKey
        self.newFingerprint = newFingerprint
        if working {
            phase = .working
        } else if let outcome {
            if case .sent = outcome {
                phase = .sent
            } else {
                phase = .failed(ActGrantCopy.outcome(outcome) ?? ActGrantCopy.couldNotConfirm)
            }
        } else {
            phase = .beforeAllow
        }
    }

    /// The key's fingerprint: only once Allow went through, and then the new key's.
    public var fingerprintShown: String? {
        phase == .sent ? newFingerprint : nil
    }

    /// Before Allow (or after a failed one): what is about to happen to the key.
    public var keyNote: String? {
        switch phase {
        case .beforeAllow, .failed:
            return hadExistingKey ? ActGrantCopy.newKeyWillBeMade : ActGrantCopy.fingerprintLater
        case .working, .sent:
            return nil
        }
    }

    public var statusText: String? {
        switch phase {
        case .sent:               return ActGrantCopy.waitingForMac
        case .failed(let text):   return text
        case .beforeAllow, .working: return nil
        }
    }

    public var allowEnabled: Bool {
        switch phase {
        case .beforeAllow:  return true
        case .failed:
            if case .expired? = outcome { return false }
            return true
        case .working, .sent: return false
        }
    }

    public var showsDone: Bool { phase == .sent }
    public var showsNotNow: Bool { phase != .sent }
}
#endif
