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
    public static let tooManyPictures = "At most 3 pictures in one message"
    public static func picturesTooLarge(host: String) -> String { "Too large for \(host): send fewer pictures" }
    public static func pictureUnreadable(host: String) -> String { "\(host) couldn't read a picture" }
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
        case .tooManyImages:     return tooManyPictures
        case .imageTooLarge:     return picturesTooLarge(host: host)
        case .imageUnreadable:   return pictureUnreadable(host: host)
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

// MARK: - Pictures

extension ActCopy {
    /// The text of a message that is only pictures (the Mac's own `imageOnlyText`).
    public static let imageOnlyText = "(image attached)"
    public static let attachPicture = "Attach a picture"
    public static let attachThisScreen = "This screen"
    public static let attachFromPhotos = "Choose from Photos"
    public static let attachPaste = "Paste"
    public static let removePicture = "Remove"

    // What the phone says itself, before anything is sent.
    public static let couldNotReadPicture = "Couldn't read that picture"
    public static let pictureTooLarge = "That picture is too large to send"
    public static let atMostThreePictures = "At most 3 pictures in one message"
    public static let picturesTooLargeTogether = "These pictures are too large together: remove one"
    public static let couldNotCaptureScreen = "Couldn't capture the screen"
    /// A picture that finished loading after attaching was no longer possible here.
    public static let pictureNotAdded = "That picture wasn't added: pictures can't be added here now"
    /// A screenshot he sent to a chat whose primary or Mac takes no pictures (too old).
    public static let hostTakesNoPictures = "That picture wasn't added: this Mac is not taking pictures right now"
    /// Paste offered more pictures than the tray has room for: it took the first ones.
    public static func tookFirstPictures(_ count: Int) -> String {
        count == 1 ? "Took the first picture: at most 3 in one message" : "Took the first \(count) pictures: at most 3 in one message"
    }

    // What the tray says when the pictures waiting can no longer go.
    public static let notTakingPictures = "This Mac is not taking pictures right now. Remove them to send the text."
    public static let picturesOverLimits = "This Mac takes fewer or smaller pictures now. Remove some to send."

    /// A message with pictures that is Not sent and can no longer be retried (its resends are used
    /// up, or its pictures are no longer kept). Its text can still be copied.
    public static let notSentNoRetry = "Not sent, and it can't be retried"

    public static func text(for problem: TrayProblem) -> String {
        switch problem {
        case .notTakingPictures: return notTakingPictures
        case .overLimits:        return picturesOverLimits
        }
    }

    /// The sentence for a picture the pipeline or the tray refused.
    public static func text(for error: PrepareError) -> String {
        switch error {
        case .unreadable: return couldNotReadPicture
        case .tooLarge:   return pictureTooLarge
        }
    }

    public static func text(for refusal: TrayRefusal) -> String {
        switch refusal {
        case .tooMany:          return atMostThreePictures
        case .tooLargeTogether: return picturesTooLargeTogether
        }
    }
}

// MARK: - Answering a tool-permission prompt

extension ActCopy {

    /// The Queue / Sessions footnote where this phone may answer the prompt itself.
    public static let answerHere = "Answer it here"

    public static let allowOnce = "Allow once"
    public static let denyAnswer = "Deny"
    /// Replaces Allow while the end of the text cannot be observed: opens the paged reader.
    public static let reviewToAllow = "Review to allow"
    public static let nextPage = "Next"
    public static let approvalSent = "Sent"
    public static let approvalExpired = "Expired: not sent within 1 minute"
    public static let approvalNotPending = "This request is no longer waiting"
    public static let approvalChanged = "This request changed: look again"
    public static let approvalScreenLeft = "You left this screen, so nothing was sent. Open it again to answer."
    public static let textNotSent = "The text of this request was not sent to this device"
    public static let readToAllow = "Scroll to the end of the text to allow it"

    /// The system prompt of the sheet that confirms one Allow.
    public static func allowReason(agent: String, tool: String, host: String) -> String {
        "Allow \(agent) to run \(tool) on \(host)"
    }
    /// The system prompt of the sheet that confirms a Deny from a notification.
    public static func denyReason(host: String, count: Int) -> String {
        count == 1 ? "Deny the request on \(host)" : "Deny \(count) requests on \(host)"
    }
    public static func approvalHeader(agent: String, host: String, tool: String) -> String {
        "\(agent) on \(host) wants to run \(tool)"
    }
    public static func agentSays(agent: String, claim: String) -> String { "\(agent) says: \(claim)" }
    public static func previewCaption(host: String) -> String { "Summary from \(host), not part of what you sign" }
    public static func allowedFrom(device: String) -> String { "Allowed from \(device)" }
    public static func deniedFrom(device: String) -> String { "Denied from \(device)" }
    public static func answeredOn(_ by: String) -> String { "Answered on \(by)" }
    public static func approvalsOff(host: String) -> String { "Approvals from devices are off on \(host)" }
    public static func keptOnHost(_ host: String) -> String { "Approve it on \(host): this session is kept on \(host)" }
    public static func timedOut(host: String) -> String { "Timed out on \(host)" }
    public static func cantCheckHere(host: String) -> String {
        "This request can't be checked here: Allow it on \(host)"
    }
    public static func clockOff(host: String) -> String {
        "This device's clock is out of step with \(host). Check the date and time."
    }

    /// Why a card can only be denied from a device.
    public static func denyOnly(_ why: ApprovalDenyOnly, host: String) -> String {
        switch why {
        case .remoteCommand:     return "Remote and production commands stay on \(host)"
        case .staysOnHost:       return "This kind of request stays on \(host)"
        case .settingsWrite:     return "Changes to Claude's or Nostromo's own settings stay on \(host)"
        case .protectedTarget(let name):
            let which = name.map { " (\(protectedName($0)))" } ?? ""
            return "Touches a protected location\(which): Allow it on \(host)"
        case .hiddenCharacters:  return "Contains hidden characters: Allow it on \(host)"
        case .tooLong:           return "Too long to check here: Allow it on \(host)"
        case .secret:            return "Contains something that looks like a secret: Allow it on \(host)"
        case .unknown:           return "This kind of request stays on \(host)"
        case .cantCheck:         return cantCheckHere(host: host)
        }
    }

    private static func protectedName(_ name: ApprovalProtectedName) -> String {
        switch name {
        case .claudeJson:     return ".claude.json"
        case .claudeFolder:   return ".claude"
        case .nostromoFolder: return ".nostromo"
        case .claudeLocalMd:  return "CLAUDE.local.md"
        case .claudeMd:       return "CLAUDE.md"
        case .agentsMd:       return "AGENTS.md"
        case .mcpJson:        return ".mcp.json"
        case .nostromoConfig: return "Nostromo's config.toml"
        }
    }

    /// The words of a refused answer. `denyOnly` is the card's own reason when the host says `deny_only`.
    public static func approvalRefusal(_ reason: ActRefusalReason?, host: String, device: String,
                                       denyOnly why: ApprovalDenyOnly?) -> String {
        switch reason {
        case .approvalsOff:   return approvalsOff(host: host)
        case .requestChanged: return approvalChanged
        case .screenLeft:     return approvalScreenLeft
        case .timedOut:       return timedOut(host: host)
        case .expired:        return approvalExpired
        case .clockSkew:      return clockOff(host: host)
        case .denyOnly:       return denyOnly(why ?? .unknown, host: host)
        case .notPending:     return approvalNotPending
        case .notAccepted, .badProof: return notAccepted(host: host, device: device)
        case .revoked, .notAct:       return revokedOnThisDevice
        case .focusClosed:    return keptOnHost(host)
        default:              return text(for: NotSentReason(refusal: reason), host: host, device: device)
        }
    }
}

/// Why the pictures waiting in the tray cannot go as they are.
public enum TrayProblem: Equatable {
    /// The primary or the host no longer takes pictures.
    case notTakingPictures
    /// The host's limits went down: the pictures no longer fit them.
    case overLimits
}

// MARK: - Perri's review on a personal Mac

extension ActCopy {
    public static let perriStart = "Start review"
    /// What VoiceOver calls the button: it names the Mac.
    public static func perriStartSpoken(host: String) -> String { "Start Perri's review on \(host)" }
    /// The system prompt of the sheet that opens an Act session for a start.
    public static func perriStartReason(host: String) -> String { "Start Perri's review on \(host)" }
    public static func perriSending(host: String) -> String { "Starting on \(host)…" }

    // What the review is doing.
    public static func perriOn(_ host: String) -> String { "Perri on \(host)" }
    public static func perriStaysOnHost(_ host: String) -> String { "Perri on \(host) · Details stay on \(host)" }
    public static func perriIdle(_ host: String, waiting: Int) -> String {
        "Perri on \(host) · \(counted(waiting, "PR")) waiting"
    }
    public static func perriQueued(at time: String) -> String { "Queued · \(time)" }
    public static func perriStartingOnHost(_ host: String) -> String { "Perri is starting on \(host)" }
    public static func perriReviewing(_ reviewed: Int, of total: Int, since time: String) -> String {
        "Reviewing · \(reviewed) of \(total) · since \(time)"
    }
    public static func perriDecisionsWaiting(_ count: Int) -> String { "\(counted(count, "decision")) waiting" }
    public static func perriWaitingForYou(_ count: Int) -> String { "Waiting for you · \(counted(count, "decision"))" }
    public static func perriDone(decided: Int, left: Int, host: String, at time: String) -> String {
        "Done · \(decided) decided, \(left) left for \(host) · \(time)"
    }
    public static func perriFailed(_ failure: PerriDeviceRunFailure?, host: String, at time: String) -> String {
        let reason: String
        switch failure {
        case .githubUnreachable:           reason = "GitHub is not reachable from \(host)"
        case .claudeUnavailable:           reason = "Claude is not available on \(host)"
        case .perriDisabled:               reason = perriNotSetUp(host: host)
        case .perriStopped, .unknown, nil: reason = "Perri stopped unexpectedly"
        }
        return "Failed · \(reason) · \(time)"
    }
    public static func perriWentToSleep(_ host: String) -> String { "\(host) went to sleep during the review" }
    public static func perriLastSeen(_ time: String) -> String { "Last seen \(time)" }
    public static let perriLastKnown = "Last known"

    // Why there is no Start here.
    public static func perriStartOnHost(_ host: String) -> String { "Start it on \(host)" }
    public static func perriSwitchedOff(host: String) -> String { "Perri from devices is off on \(host)" }
    public static func perriNotSetUp(host: String) -> String { "Perri is not set up on \(host)" }

    /// Why this phone's own start did not happen, nil while it still may (or when it did).
    public static func perriStartFailure(_ phase: PerriStartAttempt.Phase, host: String, device: String) -> String? {
        switch phase {
        case .authenticating, .sending, .started: return nil
        case .notSent:  return "Not started: \(noConnection)"
        case .noAnswer: return "Not started: no answer from \(host)"
        // It may have started: "Not started" would be a guess.
        case .refused(.mayHaveReached?): return "It may have reached \(host). Check there before starting again."
        case .refused(let reason):
            return "Not started: \(perriStartRefusal(reason, host: host, device: device))"
        }
    }

    private static func perriStartRefusal(_ reason: ActRefusalReason?, host: String, device: String) -> String {
        switch reason {
        case .perriOff:         return perriSwitchedOff(host: host)
        case .perriUnavailable: return perriNotSetUp(host: host)
        case .rateLimited:      return "Too many actions, wait a moment"
        case .expired:          return "Expired, try again"
        case .egressMetadata:   return "Details stay on \(host)"
        case .clockSkew:        return clockOff(host: host)
        case .focusClosed:      return staysOnHost(host)
        default:                return text(for: NotSentReason(refusal: reason), host: host, device: device)
        }
    }

    private static func counted(_ count: Int, _ noun: String) -> String { count == 1 ? "1 \(noun)" : "\(count) \(noun)s" }
}
