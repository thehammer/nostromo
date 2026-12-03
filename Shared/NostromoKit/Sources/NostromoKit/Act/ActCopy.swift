// NostromoKit — ActCopy.swift
//
// Every sentence of the Act tier's send states, in one place so a test can pin them and no view
// hand-types one (pattern: `HostedChatCopy`). The reasons are the daemon's `ActRefusal`s as the
// phone says them; `device` is the device's own name from its credential, never the word "iPhone".

import Foundation

public enum ActCopy {

    // MARK: Send states

    public static let sending = "Sending"
    public static func queued(host: String) -> String { "Queued on \(host)" }
    public static let delivered = "Delivered"
    public static func takenBack(host: String) -> String { "Taken back on \(host)" }
    public static let notSent = "Not sent"
    public static let retry = "Retry"
    public static let copy = "Copy"
    public static let dismiss = "Dismiss"
    public static let keep = "Keep"
    public static let discardTitle = "Discard this message?"
    /// Dismissing a message that may have reached the host discards the only copy of its text.
    public static func discardMayHaveReached(_ host: String) -> String {
        "It may have reached \(host), and its text is gone once you discard it. Copy it first if you need it."
    }

    // MARK: Not sent: the reasons

    public static let noConnection = "No connection"
    public static func hostUnreachable(_ host: String) -> String { "\(host) is not reachable" }
    public static let revokedOnThisDevice = "Revoked on this device"
    public static func notAccepted(host: String, device: String) -> String {
        "\(host) has not accepted this \(device)"
    }
    public static let focusClosed = "This focus no longer accepts messages from devices"
    public static let rateLimited = "Too many messages, wait a moment"
    public static let expired = "Expired, send again"
    public static func staysOnHost(_ host: String) -> String { "This focus stays on \(host)." }
    public static func stoppedOnHost(_ host: String) -> String { "Stopped on \(host) before it was sent" }
    public static func couldNotDeliver(_ host: String) -> String { "\(host) could not deliver it" }
    public static func slashCommandsStay(_ host: String) -> String { "Slash commands stay on \(host)" }
    /// The host recorded the message and stopped before it said how it ended.
    public static func mayHaveReached(_ host: String) -> String {
        "It may have reached \(host). Check there before sending again."
    }
    public static func fileMentionsStay(_ host: String) -> String { "File mentions stay on \(host)" }
    public static let tooLong = "Too long to send"
    public static let emptyMessage = "Nothing to send"
    public static func answerOnHost(_ host: String) -> String { "Answer it on \(host)" }
    /// The box's place while the conversation is still loading.
    public static let loading = "Loading"
    /// The primary does not serve Act, or Act cannot be used for a reason with no sentence of its own.
    public static func sendingNotAvailable(device: String) -> String { "Sending isn't available from this \(device)" }

    /// The words of one not-sent reason.
    public static func text(for reason: NotSentReason, host: String, device: String) -> String {
        switch reason {
        case .noConnection:      return noConnection
        case .hostUnreachable:   return hostUnreachable(host)
        case .revoked:           return revokedOnThisDevice
        case .notAccepted:       return notAccepted(host: host, device: device)
        case .focusClosed:       return focusClosed
        case .rateLimited:       return rateLimited
        case .expired:           return expired
        case .egressMetadata:    return staysOnHost(host)
        case .stoppedOnHost:     return stoppedOnHost(host)
        case .couldNotDeliver:   return couldNotDeliver(host)
        case .slashCommand:      return slashCommandsStay(host)
        case .mayHaveReached:    return mayHaveReached(host)
        case .fileMention:       return fileMentionsStay(host)
        case .tooLong:           return tooLong
        case .empty:             return emptyMessage
        }
    }

    // MARK: The Act session

    public static let sendingUnlocked = "Sending unlocked"
    public static let lock = "Lock"
    /// The system prompt of the Face ID / passcode sheet that opens an Act session.
    public static let unlockReason = "Unlock sending from this device"
    /// The system prompt of the sheet that confirms an Act grant.
    public static let grantReason = "Allow this device to send messages to your Mac sessions"

    // MARK: The grant

    /// `device`: this device's own name.
    public static func confirmedByAnotherDevice(device: String) -> String {
        "Act on this \(device) was confirmed by another device. Revoke it on your Mac."
    }
    /// Why acting is off while the key cannot be read (the phone is locked): not an alarm.
    public static func unlockToSend(device: String) -> String { "Unlock this \(device) to send" }
    /// Why acting is off while the key stays unreadable on an unlocked phone: Withdraw is offered.
    public static func keyUnusable(device: String) -> String {
        "This \(device)'s signing key can't be used. Withdraw and grant again."
    }
    public static let anotherDeviceConfirmed = "Another device confirmed this grant"
    public static let grantContested = "Two devices answered the same request, so Act was switched off. Ask again on your Mac."
    public static let grantLapsed = "The request to allow sending was not confirmed in time."
}
