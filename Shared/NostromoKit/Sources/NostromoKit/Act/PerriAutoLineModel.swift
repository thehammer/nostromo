// NostromoKit — PerriAutoLineModel.swift
//
// Perri's auto mode on one Mac as the phone's Perri tab shows it, as a pure value: the Mac's last card, what
// this device may do there and where its own last tap stands, turned into lines and controls. The view draws it
// and composes nothing.
//
//   * Turn off is offered whenever it is on, to any paired phone, for personal and work Macs.
//   * Turn on and Keep it on are offered only where the Mac says a device may (`device_arm`), to a device that
//     holds Act and that the Mac accepted.
//   * A Mac that is away, or a phone with no link, shows what was last seen and never a current "on".

import Foundation

/// Where this phone's own last tap on one Mac's auto mode stands. Data only.
public struct PerriAutoAttempt: Equatable {
    public enum Kind: Equatable { case turnOn, keepOn, turnOff }

    public enum Phase: Equatable {
        /// Face ID is up (or about to be): nothing was sent for this tap yet.
        case authenticating
        case sending
        /// The Mac did it. `atMs` is the Mac's clock.
        case accepted(atMs: Int64)
        case refused(ActRefusalReason?)
        /// Its minute passed before it could go out.
        case expired
        /// A turn off nobody answered.
        case noAnswer
    }

    /// Names this tap, on this phone only: not the action id, and no host.
    public let id: String
    public let kind: Kind
    public internal(set) var phase: Phase

    public init(id: String, kind: Kind, phase: Phase) {
        self.id = id
        self.kind = kind
        self.phase = phase
    }
}

/// Everything one Mac's auto line is drawn from.
public struct PerriAutoLineInput: Equatable {
    public var host: String
    public var card: PerriDeviceAutoCard
    /// This device holds Act, under its own key.
    public var holdsAct: Bool
    /// The Mac accepted this device.
    public var isAccepted: Bool
    /// The Mac is not connected, or this phone's own link is down: what is known may be old.
    public var isAway: Bool
    /// This device's own name, as `ActCopy` takes it.
    public var device: String
    /// When this phone's own Turn off was taken there.
    public var turnedOffHereAtMs: Int64?
    public var attempt: PerriAutoAttempt?
    public var now: Date
    public var timeZone: TimeZone

    public init(host: String, card: PerriDeviceAutoCard, holdsAct: Bool = true, isAccepted: Bool = true,
                isAway: Bool = false, device: String, turnedOffHereAtMs: Int64? = nil,
                attempt: PerriAutoAttempt? = nil, now: Date, timeZone: TimeZone = .current) {
        self.host = host
        self.card = card
        self.holdsAct = holdsAct
        self.isAccepted = isAccepted
        self.isAway = isAway
        self.device = device
        self.turnedOffHereAtMs = turnedOffHereAtMs
        self.attempt = attempt
        self.now = now
        self.timeZone = timeZone
    }
}

public struct PerriAutoLineModel: Equatable {
    public struct Line: Equatable {
        public enum Kind: Equatable {
            /// It posts without asking: drawn in the accent.
            case on
            case state
            case detail
            /// Where to do what this phone may not.
            case blocked
            /// Why this phone's own last tap did not happen.
            case notDone
            /// The Mac is away: this is what was last seen.
            case lastKnown
        }

        public let kind: Kind
        public let text: String

        public init(_ kind: Kind, _ text: String) {
            self.kind = kind
            self.text = text
        }
    }

    public enum Control: Equatable {
        case turnOn(isEnabled: Bool)
        case keepOn(isEnabled: Bool)
        case turnOff(isEnabled: Bool)
    }

    public let lines: [Line]
    public let controls: [Control]
    /// The lines as VoiceOver reads them.
    public let accessibilityLabel: String

    public init(_ input: PerriAutoLineInput) {
        let shown = input.isAway ? Self.away(input) : Self.current(input)
        lines = shown.lines
        controls = shown.controls
        accessibilityLabel = shown.lines
            .map { $0.text.replacingOccurrences(of: " · ", with: ", ") }
            .joined(separator: ". ")
    }

    /// Whether this device may turn it on there, or keep it on, as the Mac and its grant say.
    static func canArm(_ card: PerriDeviceAutoCard, holdsAct: Bool, isAccepted: Bool) -> Bool {
        card.deviceArm == .allowed && holdsAct && isAccepted
    }

    // MARK: - The states

    private typealias Shown = (lines: [Line], controls: [Control])

    private static func away(_ input: PerriAutoLineInput) -> Shown {
        var lines = [Line(.lastKnown, ActCopy.perriAutoWas(on: input.card.isOn, host: input.host))]
        if input.card.isOn { lines.append(Line(.blocked, ActCopy.perriAutoTurnOffAt(input.host))) }
        return (lines, [])
    }

    private static func current(_ input: PerriAutoLineInput) -> Shown {
        switch input.card.state {
        case .on, .reconfirmDue:
            return on(input)
        case .off, .tripped, .lapsed:
            return off(input)
        case .unavailable:
            return ([Line(.state, ActCopy.perriAutoUnavailable(host: input.host))], [])
        case .unknown:
            // It may be on: the kill switch stays.
            return ([Line(.state, ActCopy.perriAutoUnreadable(host: input.host))] + notDone(input), [.turnOff(isEnabled: true)])
        }
    }

    private static func on(_ input: PerriAutoLineInput) -> Shown {
        let card = input.card
        let onLine = Line(.on, ActCopy.perriAutoOn(posted: card.postsSinceArmed,
                                                   last: card.lastPostMin.map { time($0, input) }))
        switch (input.attempt?.kind, input.attempt?.phase) {
        case (.turnOff, .sending):
            return ([onLine, Line(.detail, ActCopy.perriAutoTurningOff)], [.turnOff(isEnabled: false)])
        case (.turnOff, .accepted):
            // The Mac said so before its next card did.
            return ([Line(.state, ActCopy.perriAutoOff)], [])
        case (.turnOn, .accepted), (.keepOn, .accepted):
            return ([onLine], [.turnOff(isEnabled: true)])
        default:
            break
        }
        var lines = [onLine]
        var controls = [Control.turnOff(isEnabled: true)]
        if card.state == .reconfirmDue {
            if let lapses = card.lapsesMin { lines.append(Line(.detail, ActCopy.perriAutoTurnsOff(at: time(lapses, input)))) }
            if canArm(card, holdsAct: input.holdsAct, isAccepted: input.isAccepted) {
                lines += travelling(input)
                controls.insert(.keepOn(isEnabled: !isArming(input)), at: 0)
            } else {
                lines.append(Line(.blocked, blocker(input, atMac: ActCopy.perriAutoKeepOnAt(input.host))))
            }
        }
        return (lines + notDone(input), controls)
    }

    private static func off(_ input: PerriAutoLineInput) -> Shown {
        let card = input.card
        if case (.turnOn, .accepted)? = input.attempt.map({ ($0.kind, $0.phase) }) {
            return ([Line(.on, PerriAutoCopy.on)], [.turnOff(isEnabled: true)])
        }
        var lines: [Line]
        switch card.state {
        case .tripped: lines = [Line(.state, PerriAutoCopy.trippedLine(card.trip))]
        case .lapsed:  lines = [Line(.state, PerriAutoCopy.lapsedLine(card.lapse))]
        default:       lines = [Line(.state, ActCopy.perriAutoOff)] + turnedOffBy(input)
        }
        guard canArm(card, holdsAct: input.holdsAct, isAccepted: input.isAccepted) else {
            return (lines + [Line(.blocked, blocker(input, atMac: ActCopy.perriAutoTurnOnAt(input.host)))], [])
        }
        lines += travelling(input) + notDone(input)
        return (lines, [.turnOn(isEnabled: !isArming(input))])
    }

    private static func turnedOffBy(_ input: PerriAutoLineInput) -> [Line] {
        guard let by = input.card.endedBy, let ended = input.card.endedMin else { return [] }
        let who: String
        switch by.kind {
        case .device:
            // A work Mac names no device: only the phone that did it knows it was this one.
            if let here = input.turnedOffHereAtMs, abs(here - ended) < 120_000 {
                who = "Turned off from this \(input.device)"
            } else {
                who = "Turned off from \(by.name.isEmpty ? "a device" : by.name)"
            }
        case .mac:   who = "Turned off at \(input.host)"
        case .local: who = "Turned off from the command line"
        case .trip, .lapse, .unknown: return []
        }
        return [Line(.detail, "\(who) · \(time(ended, input))")]
    }

    // MARK: - This phone's own tap

    private static func isArming(_ input: PerriAutoLineInput) -> Bool {
        guard let attempt = input.attempt, attempt.kind != .turnOff else { return false }
        return attempt.phase == .authenticating || attempt.phase == .sending
    }

    private static func travelling(_ input: PerriAutoLineInput) -> [Line] {
        guard let attempt = input.attempt, attempt.phase == .sending else { return [] }
        switch attempt.kind {
        case .turnOn:  return [Line(.detail, ActCopy.perriAutoTurningOn)]
        case .keepOn:  return [Line(.detail, ActCopy.perriAutoKeepingOn)]
        case .turnOff: return []
        }
    }

    private static func notDone(_ input: PerriAutoLineInput) -> [Line] {
        guard let attempt = input.attempt else { return [] }
        let reason: ActRefusalReason?
        switch attempt.phase {
        case .authenticating, .sending, .accepted: return []
        case .refused(let why):                    reason = why
        case .expired:                             reason = .expired
        case .noAnswer:                            reason = nil
        }
        // A tap on what is not on offer any more is not news.
        guard (attempt.kind == .turnOn) != (input.card.isOn || input.card.state == .unknown) else { return [] }
        let words = attempt.kind == .turnOff
            ? ActCopy.perriAutoOffRefusal(reason, host: input.host)
            : ActCopy.perriAutoRefusal(reason, host: input.host, device: input.device)
        return [Line(.notDone, words)]
    }

    /// Why this device is offered no way to turn it on, or keep it on. `atMac` says to do it there.
    private static func blocker(_ input: PerriAutoLineInput, atMac: String) -> String {
        guard input.holdsAct else { return atMac }
        switch input.card.deviceArm {
        case .allowed:             return ActCopy.notAccepted(host: input.host, device: input.device)
        case .atMacOnly, .unknown: return atMac
        case .switchedOff:         return ActCopy.perriSwitchedOff(host: input.host)
        case .perriOff:            return ActCopy.perriNotSetUp(host: input.host)
        case .notConfiguredAtMac:  return ActCopy.perriAutoTurnOnAtFirst(input.host)
        case .unavailable:         return ActCopy.perriAutoNotAvailable(input.host)
        }
    }

    private static func time(_ ms: Int64, _ input: PerriAutoLineInput) -> String {
        PerriCardTime.string(ms: ms, now: input.now, timeZone: input.timeZone)
    }
}

/// The sheet a person reads before turning auto mode on, or keeping it on, from a phone. What it draws is what
/// is signed: `rules` is the text on screen, and it can be confirmed only when its digest is the one the Mac says.
public struct PerriAutoSheetModel: Equatable, Identifiable {
    public let host: String
    public let op: PerriAutoOp
    /// nil when this build has no text for the Mac's version.
    public let rules: PerriAutoRules?
    public let canConfirm: Bool

    public var id: String { "\(host)|\(op.rawValue)" }

    public init(host: String, card: PerriDeviceAutoCard, op: PerriAutoOp) {
        self.host = host
        self.op = op
        rules = PerriAutoRules.rules(for: card.rulesVersion)
        canConfirm = rules != nil && rules?.scopeDigest == card.scopeDigest
    }

    public var title: String {
        switch op {
        case .arm:       return PerriAutoCopy.sheetTitle
        case .reconfirm: return "Keep Perri's auto mode on?"
        }
    }

    public var lines: [String] { rules?.lines(postsAs: PerriAutoRules.phoneAccount(host: host)) ?? [] }

    public var footnote: String { "You can turn it off here at any time" }

    public var confirmTitle: String {
        switch op {
        case .arm:       return "Turn on"
        case .reconfirm: return ActCopy.perriAutoKeepOn
        }
    }

    /// Why it cannot be confirmed here.
    public var blockedLine: String? {
        if canConfirm { return nil }
        return rules == nil ? PerriAutoRules.updateNostromo : "This can't be checked here: turn it on at \(host)"
    }

    /// What the Face ID prompt says it is for.
    var promptReason: String {
        switch op {
        case .arm:       return ActCopy.perriAutoTurnOnSpoken(host: host)
        case .reconfirm: return ActCopy.perriAutoKeepOnSpoken(host: host)
        }
    }
}
