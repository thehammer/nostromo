// NostromoKit — PerriReviewCardModel.swift
//
// The review card of one personal Mac in the phone's Perri tab, as a pure value: what the Mac last said of
// its review (`PerriDeviceState`), whether the Mac is away, what this device may do, and where this phone's
// own last tap on Start stands, turned into lines and one control. The view draws it and composes nothing.
//
// What the card must never do is say something false:
//   * a Mac that went away wins over the run it last reported;
//   * the phone's own link being down is not the Mac being away: the review goes on, the card is "Last known";
//   * after the Mac said a run started, the card never goes back to idle while the projection lags;
//   * a gate that is not open comes with no queue count, so none is shown;
//   * only a current frame may say nothing is waiting, and then there is no Start.

import Foundation

/// Where this phone's own last tap on Start review stands, for one Mac. Data only.
public struct PerriStartAttempt: Equatable {
    public enum Phase: Equatable {
        /// Face ID is up (or about to be): nothing was sent for this tap yet.
        case authenticating
        /// The signed start is on its way: no answer yet.
        case sending
        /// The Mac started a run, or said one was already running. `atMs` is the Mac's clock.
        case started(runId: String, atMs: Int64)
        case refused(ActRefusalReason?)
        /// It could not go out: this phone has no connection.
        case notSent
        /// Sent, and no answer within 30 s.
        case noAnswer
    }

    /// Names this tap, on this phone only: not the action id, and no host.
    public let id: String
    public internal(set) var phase: Phase

    public init(id: String, phase: Phase) {
        self.id = id
        self.phase = phase
    }

    /// The tap has no outcome yet.
    var isInFlight: Bool { phase == .authenticating || phase == .sending }
}

/// Everything the review card of one Mac is drawn from.
public struct PerriReviewCardInput: Equatable {
    public var host: String
    public var egress: HostEgress
    /// The paired Mac says this Mac is not connected to it.
    public var isAway: Bool
    public var lastSeen: Date?
    /// This phone's own link is live, so what is shown is current.
    public var isCurrent: Bool
    /// A start could go out now. False for the seconds of a quiet reconnect too, when the card is still current.
    public var canSend: Bool
    public var projection: PerriDeviceState?
    /// This device holds Act, under its own key.
    public var holdsAct: Bool
    /// The Mac accepted this device.
    public var isAccepted: Bool
    /// This device's own name, as `ActCopy` takes it.
    public var device: String
    public var attempt: PerriStartAttempt?
    public var now: Date
    public var timeZone: TimeZone

    public init(host: String, egress: HostEgress, isAway: Bool = false, lastSeen: Date? = nil,
                isCurrent: Bool = true, canSend: Bool = true, projection: PerriDeviceState?,
                holdsAct: Bool = true, isAccepted: Bool = true, device: String, attempt: PerriStartAttempt? = nil,
                now: Date, timeZone: TimeZone = .current) {
        self.host = host
        self.egress = egress
        self.isAway = isAway
        self.lastSeen = lastSeen
        self.isCurrent = isCurrent
        self.canSend = canSend
        self.projection = projection
        self.holdsAct = holdsAct
        self.isAccepted = isAccepted
        self.device = device
        self.attempt = attempt
        self.now = now
        self.timeZone = timeZone
    }
}

public struct PerriReviewCardModel: Equatable {
    public struct Line: Equatable {
        public enum Kind: Equatable {
            /// What the review is doing: the card's first line.
            case status
            case detail
            /// Why there is no Start button here.
            case blocked
            /// Why this phone's own last start did not happen.
            case notStarted
            /// This phone's link is down: the card is last-known.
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
        case none
        case start(isEnabled: Bool)
        /// The signed start is travelling: a spinner in the button's place.
        case starting
    }

    public let lines: [Line]
    public let control: Control
    /// The lines as VoiceOver reads them.
    public let accessibilityLabel: String

    /// nil when there is no card: a personal Mac that has sent no `perri_device_state`.
    public init?(_ input: PerriReviewCardInput) {
        guard let card = Self.card(input) else { return nil }
        lines = card.lines
        control = card.control
        accessibilityLabel = card.lines
            .map { $0.text.replacingOccurrences(of: " · ", with: ", ") }
            .joined(separator: ". ")
    }

    // MARK: - The rows

    private typealias Card = (lines: [Line], control: Control)

    /// The run as the card shows it.
    private enum Shown {
        case none
        case queued(atMs: Int64)
        case running(PerriDeviceRun)
        case ended(PerriDeviceRun)
        /// A state this build does not know: it might be a review in progress.
        case unknown

        var isActive: Bool {
            switch self {
            case .queued, .running: return true
            case .none, .ended, .unknown: return false
            }
        }
    }

    private static func card(_ input: PerriReviewCardInput) -> Card? {
        let host = input.host
        guard input.egress == .personal else {
            return ([Line(.status, ActCopy.perriStaysOnHost(host))], .none)
        }
        guard let projection = input.projection else { return nil }
        let shown = shown(projection, attempt: input.attempt)

        if input.isAway {
            var lines = [Line(.status, shown.isActive ? ActCopy.perriWentToSleep(host) : ActCopy.hostUnreachable(host))]
            // The Mac's own last frame can be later than the last list of Macs that named it.
            let seen = max(date(ms: projection.updatedAtMs), input.lastSeen ?? .distantPast)
            lines.append(Line(.detail, ActCopy.perriLastSeen(time(seen, input))))
            return (lines, .none)
        }

        // A count of 0 in a frame that is not current says nothing about now.
        let nothingWaiting = projection.gate == .open && projection.queueCount == 0 && input.isCurrent
        var card: Card
        switch shown {
        case .queued(let atMs):
            card = ([Line(.status, ActCopy.perriQueued(at: time(ms: atMs, input))),
                     Line(.detail, ActCopy.perriStartingOnHost(host))], .none)
        case .running(let run):
            card = ([Line(.status, ActCopy.perriReviewing(run.reviewed, of: run.total,
                                                          since: time(ms: run.startedAtMs, input)))], .none)
            if run.waiting > 0 { card.lines.append(Line(.detail, ActCopy.perriDecisionsWaiting(run.waiting))) }
        case .ended(let run):
            var lines = endedLines(run, input)
            if nothingWaiting {
                lines.append(Line(.detail, ActCopy.perriNothingWaiting(host)))
            } else if projection.gate == .open, projection.queueCount > 0 {
                lines.append(Line(.detail, ActCopy.perriIdle(host, waiting: projection.queueCount)))
            }
            card = withStart(lines, nothingWaiting: nothingWaiting, projection: projection, input: input)
        case .unknown:
            card = ([Line(.status, ActCopy.perriOn(host)), Line(.blocked, ActCopy.perriStartOnHost(host))], .none)
        case .none:
            let status: String
            if projection.gate != .open {
                status = ActCopy.perriOn(host)
            } else if nothingWaiting {
                status = ActCopy.perriNothingWaiting(host)
            } else {
                status = ActCopy.perriIdle(host, waiting: projection.queueCount)
            }
            card = withStart([Line(.status, status)], nothingWaiting: nothingWaiting, projection: projection,
                             input: input)
        }
        if !input.isCurrent { card.lines.append(Line(.lastKnown, ActCopy.perriLastKnown)) }
        return card
    }

    private static func shown(_ projection: PerriDeviceState, attempt: PerriStartAttempt?) -> Shown {
        if case .started(let runId, let atMs)? = attempt?.phase, !hasCaughtUp(projection, runId: runId, atMs: atMs) {
            return .queued(atMs: atMs)
        }
        guard let run = projection.run else { return .none }
        switch run.state {
        case .queued:        return .queued(atMs: run.startedAtMs)
        case .running:       return .running(run)
        case .done, .failed: return .ended(run)
        case .unknown:       return .unknown
        }
    }

    /// Whether the Mac's projection already accounts for the run it said it started. Both times are the
    /// Mac's own clock, and it records the run before it answers, so a frame made after the answer that
    /// names another run, or whose gate has closed, is the newer truth.
    private static func hasCaughtUp(_ projection: PerriDeviceState, runId: String, atMs: Int64) -> Bool {
        if projection.run?.runId == runId { return true }
        return projection.updatedAtMs > atMs && (projection.run != nil || projection.gate != .open)
    }

    private static func endedLines(_ run: PerriDeviceRun, _ input: PerriReviewCardInput) -> [Line] {
        let at = time(ms: run.endedAtMs ?? run.updatedAtMs, input)
        if run.state == .failed {
            return [Line(.status, ActCopy.perriFailed(run.failure, host: input.host, at: at))]
        }
        let done = ActCopy.perriDone(decided: run.decided, left: run.leftForHost, host: input.host, at: at)
        guard run.waiting > 0 else { return [Line(.status, done)] }
        return [Line(.status, ActCopy.perriWaitingForYou(run.waiting)), Line(.detail, done)]
    }

    // MARK: - Start

    /// `lines` with what this device may do about them, and where its own last tap stands.
    private static func withStart(_ lines: [Line], nothingWaiting: Bool, projection: PerriDeviceState,
                                  input: PerriReviewCardInput) -> Card {
        if input.attempt?.phase == .sending {
            return ([Line(.status, ActCopy.perriSending(host: input.host))], .starting)
        }
        if let blocker = blocker(projection, input) { return (lines + [Line(.blocked, blocker)], .none) }
        if nothingWaiting { return (lines, .none) }
        let failure = input.attempt.flatMap {
            ActCopy.perriStartFailure($0.phase, host: input.host, device: input.device)
        }
        return (lines + (failure.map { [Line(.notStarted, $0)] } ?? []),
                .start(isEnabled: input.isCurrent && input.canSend && input.attempt?.phase != .authenticating))
    }

    /// Why this card offers no Start, nil when it does.
    private static func blocker(_ projection: PerriDeviceState, _ input: PerriReviewCardInput) -> String? {
        if !input.holdsAct { return ActCopy.perriStartOnHost(input.host) }
        if !input.isAccepted { return ActCopy.notAccepted(host: input.host, device: input.device) }
        switch projection.gate {
        case .open:        return nil
        case .switchedOff: return ActCopy.perriSwitchedOff(host: input.host)
        case .perriOff:    return ActCopy.perriNotSetUp(host: input.host)
        case .unknown:     return ActCopy.perriStartOnHost(input.host)
        }
    }

    // MARK: - Times

    private static func date(ms: Int64) -> Date { Date(timeIntervalSince1970: TimeInterval(ms) / 1000) }

    private static func time(ms: Int64, _ input: PerriReviewCardInput) -> String { time(date(ms: ms), input) }

    private static func time(_ date: Date, _ input: PerriReviewCardInput) -> String {
        PerriCardTime.string(date, now: input.now, timeZone: input.timeZone)
    }
}
