// NostromoKit — ActSendState.swift
//
// The states of one message sent from the device, and the reasons it may not have gone (operator
// decisions A10-A12): Sending → (Queued on <host>) → Delivered | Taken back on <host> | Not sent
// (reason, text back in the box, Retry).

import Foundation
import CoreGraphics

/// Why a message was not sent, in the phone's terms (`ActCopy.text(for:host:device:)` words it).
public enum NotSentReason: Equatable {
    case noConnection
    case hostUnreachable
    case revoked
    case notAccepted
    case focusClosed
    case rateLimited
    case expired
    case egressMetadata
    case stoppedOnHost
    case couldNotDeliver
    case slashCommand
    case mayHaveReached
    case fileMention
    case tooLong
    case empty
    case tooManyImages
    case imageTooLarge
    case imageUnreadable

    /// The daemon's `ActRefusal` as the phone reads it. A reason it cannot name is "could not deliver".
    init(refusal: ActRefusalReason?) {
        switch refusal {
        case .notAct, .revoked:            self = .revoked
        case .notAccepted, .badProof:      self = .notAccepted
        case .expired, .clockSkew:         self = .expired
        case .rateLimited:                 self = .rateLimited
        case .hostUnreachable:             self = .hostUnreachable
        case .egressMetadata:              self = .egressMetadata
        case .focusClosed:                 self = .focusClosed
        case .tooLong:                     self = .tooLong
        case .slashCommand:                self = .slashCommand
        case .fileMention:                 self = .fileMention
        case .stoppedOnHost:               self = .stoppedOnHost
        case .mayHaveReached:              self = .mayHaveReached
        case .tooManyImages:               self = .tooManyImages
        case .imageTooLarge:               self = .imageTooLarge
        case .imageUnreadable:             self = .imageUnreadable
        case .sessionEnded, .notAnswerable, .malformed, .unknown, nil,
             .approvalsOff, .requestChanged, .timedOut, .denyOnly, .notPending:
            self = .couldNotDeliver
        }
    }
}

public enum SendState: Equatable {
    case sending
    /// Waiting in the session's queue behind a turn.
    case queued
    case delivered
    /// The Mac took it back out of the queue.
    case takenBack
    case notSent(NotSentReason)

    /// Delivered, taken back and not sent are each the last word.
    public var isTerminal: Bool {
        switch self {
        case .sending, .queued: return false
        case .delivered, .takenBack, .notSent: return true
        }
    }
}

/// What the row draws of one picture of a message: never its bytes.
public struct OutgoingImage: Equatable {
    public let thumbnail: CGImage
    public let byteCount: Int
    public let source: ImageSource

    public init(thumbnail: CGImage, byteCount: Int, source: ImageSource) {
        self.thumbnail = thumbnail
        self.byteCount = byteCount
        self.source = source
    }

    init(_ prepared: PreparedImage) {
        self.init(thumbnail: prepared.thumbnail, byteCount: prepared.byteCount, source: prepared.source)
    }
}

/// One message the operator sent from the device.
public struct OutgoingMessage: Identifiable, Equatable {
    /// The action id.
    public let id: String
    public let text: String
    /// The pictures it carries (thumbnails and sizes only).
    public internal(set) var images: [OutgoingImage] = []
    /// When the operator tapped Send, on the monotonic clock.
    public let tappedAt: ContinuousClock.Instant
    /// The signed action as it goes (and as Retry sends it again).
    public internal(set) var envelope: ActEnvelope
    public internal(set) var state: SendState
    /// Whether the signed action ever went onto the socket.
    public internal(set) var transmitted: Bool
    /// It was sent and the link dropped before an answer: where it stands is not known.
    public internal(set) var inDoubt: Bool
    /// The ids of the turns in the host's transcript window when the host reported this delivered
    /// (nil until then). Only memory; it is how "the window has moved past" is told.
    var windowAtDelivery: Set<String>? = nil
}

/// Whether the operator may send into this focus now, and if not, why (what the box says).
public enum SendAvailability: Equatable {
    case ok
    /// This device holds View: there is no box at all.
    case watch
    /// The host has not accepted this device's key.
    case notAccepted(host: String)
    /// The Mac switched device messages off for this focus.
    case focusClosed
    /// The device holds Act but cannot use it: another key was confirmed, no key, or the primary
    /// does not serve Act.
    case noAct
    /// What is shown is not current (no link, the host is away, the focus stays on the host).
    case notCurrent
}

/// Where one Stop or answer stands.
public enum ControlState: Equatable {
    case sending
    case stopped
    /// A Stop found no turn running (or not the turn it named).
    case notRunning
    case answered(by: String, choice: String?)
    /// Someone else answered first.
    case answeredElsewhere(by: String, choice: String?)
    case failed(NotSentReason)
}

public struct ControlProgress: Equatable {
    public let actionId: String
    public internal(set) var state: ControlState
}

/// Where the operator's answer to one waiting prompt (a card) stands. Keyed by card id.
public enum ApprovalChoiceState: Equatable {
    /// The Face ID / passcode prompt (or the Act session's) is up.
    case authenticating
    /// Signed and sent: waiting for the host.
    case sent(ApprovalChoice)
    /// The host applied it.
    case answered(ApprovalChoice)
    /// Someone else answered first (`by`: a device's name or the Mac's).
    case answeredElsewhere(by: String)
    /// The host (or this phone) refused it, with the daemon's word.
    case refused(ActRefusalReason?)
    /// Not sent within a minute of the signature.
    case expired
    /// It could not go out (no link), so nothing was sent.
    case notSent(NotSentReason)

    /// An answer is under way: Allow and Deny are both off.
    public var isInFlight: Bool {
        switch self {
        case .authenticating, .sent: return true
        default: return false
        }
    }
}
