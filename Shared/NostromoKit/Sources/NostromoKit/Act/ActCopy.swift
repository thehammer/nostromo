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
        case .uncheckedCommand:  return "Too complex to check here: Allow it on \(host)"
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
    public static func perriNothingWaiting(_ host: String) -> String { "Perri on \(host) · Nothing waiting" }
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

// MARK: - Perri's decisions

extension ActCopy {

    // What a decision is about and what she recommends.
    static func perriBatch(_ count: Int, label: PerriDeviceBatchLabel?) -> String {
        switch label {
        case .dependencyBumps: return "\(count) dependency bumps"
        case .trivialChanges:  return "\(count) trivial changes"
        case .cleanPrs:        return "\(count) clean PRs"
        case .unknown, nil:    return "\(count) PRs"
        }
    }
    static func perriChecks(_ ci: CiState) -> String {
        switch ci {
        case .success: return "CI passed"
        case .pending: return "CI pending"
        case .failure: return "CI failed"
        case .unknown: return "CI unknown"
        }
    }
    static func perriRecommendation(_ word: PerriDeviceRecommendation, isBatch: Bool) -> String? {
        switch word {
        case .requestChanges: return "Request changes"
        case .approve:        return isBatch ? "Approve all" : "Approve"
        case .comment:        return "Approve with a comment"
        case .discuss:        return "Discuss"
        case .skip, .unknown: return nil
        }
    }
    static func perriDetailsOn(_ host: String) -> String { "Details on \(host)" }
    static func perriDiscuss(host: String) -> String { "Perri wants to talk this through · \(ReasonPhrases.answerOn(host: host))" }
    static func perriTextWithheld(_ why: PerriDeviceTextWithheld, host: String) -> String {
        switch why {
        case .protected: return perriDetailsOn(host)
        case .secret:    return "Contains something that looks like a secret: read it on \(host)"
        case .tooLong:   return "Too long to read here: read it on \(host)"
        case .unknown:   return "Read it on \(host)"
        }
    }

    /// Why auto mode did not post it: the Mac's own words (`macOS/NostromoTests/PerriCardModelsTests.swift`).
    public static func perriAutoSkip(_ why: PerriDeviceAutoSkip) -> String {
        switch why {
        case .ownPr:           return "authored by you: not auto-reviewed"
        case .repoNotAllowed:  return "this repository is not in auto mode's list"
        case .recommendation:  return "Perri did not recommend a verdict"
        case .lowConfidence:   return "Perri was not confident enough"
        case .checksIncomplete, .commandsDenied: return "Perri could not check everything"
        case .secretInDraft:   return "the review may contain a secret: read it first"
        case .batchMember:     return "one PR in the batch needs you"
        case .ciNotGreen:      return "checks are not green"
        case .turnedOff:       return "auto mode was turned off"
        case .rateLimit:       return "auto mode hit its hourly limit"
        case .workHost:        return "auto mode is not allowed on this Mac"
        case .identityChanged: return "the GitHub account changed"
        case .alreadyReviewed: return "you already reviewed this head"
        case .unsafeText:      return "her text has a link, mention or HTML"
        case .authorNotTrusted: return "the author is not a member or collaborator"
        case .unknown:         return "auto mode did not post this"
        }
    }

    // On the card.
    public static let perriAutoTag = "Auto"
    public static let perriAutoTagSpoken = "Auto mode"
    public static let perriRecommendedHint = "Perri recommends this"

    // The sheet that shows the review she drafted.
    public static let perriReviewTitle = "Perri's review"
    public static let perriReviewLoading = "Loading the review…"
    public static func perriReviewUnavailable(host: String) -> String { "No answer from \(host)" }
    public static func perriReviewWithheld(_ why: PerriDeviceReviewWithheld, host: String) -> String {
        switch why {
        case .protected:             return perriTextWithheld(.protected, host: host)
        case .secret:                return perriTextWithheld(.secret, host: host)
        case .tooLong:               return perriTextWithheld(.tooLong, host: host)
        case .notOpen:               return perriNotOpen
        case .perriOff:              return perriSwitchedOff(host: host)
        case .notAccepted, .unknown: return perriTextWithheld(.unknown, host: host)
        }
    }

    // Why it cannot be answered here.
    static let perriNotOpen = "This decision is no longer open"
    static func perriCantCheckHere(host: String) -> String {
        "This decision can't be checked here: answer it on \(host)"
    }

    // The confirmation before an approval against her recommendation.
    public static let perriAgainstTitle = "Approve against Perri's recommendation?"
    public static let perriAgainstConfirm = "Approve"
    public static let perriAgainstCancel = "Cancel"

    // Where the answer stands.
    static let perriAnswerSending = "Sending…"
    static let perriPosting = "Posting…"
    static let perriPostingByAuto = "Posting by auto mode…"
    static let perriStale = "Changed since Perri read it"
    static func perriLeft(host: String) -> String { "Left for \(host)" }
    static func perriPosted(_ answer: PerriDeviceAnswer) -> String {
        switch answer {
        case .approve:         return "Approved"
        case .requestChanges:  return "Changes requested"
        case .leave, .unknown: return "Posted"
        }
    }
    /// `Answered on kobe: Request changes`, without the answer when this build does not know it.
    static func perriAnswered(on by: String, _ answer: PerriDeviceAnswer, host: String, byAuto: Bool = false) -> String {
        let lead = byAuto ? "Answered by auto mode on \(by)" : answeredOn(by)
        switch answer {
        case .approve:        return "\(lead): Approve"
        case .requestChanges: return "\(lead): Request changes"
        case .leave:          return "\(lead): \(perriLeft(host: host))"
        case .unknown:        return lead
        }
    }

    /// Why an answered decision was not posted.
    static func perriNotPosted(_ why: PerriDeviceNotPosted?, host: String) -> String {
        switch why {
        case .headMoved:         return "Changed on GitHub since Perri read it"
        case .prClosed:          return "The PR is closed"
        case .ownPr:             return "This is your own PR"
        case .anchorGone:        return "A commented line is no longer in the diff: answer it on \(host)"
        case .githubRefused:     return "GitHub refused it"
        case .outcomeUnknown:    return "Check it on GitHub: it may have been posted"
        case .githubUnreachable: return "GitHub was not reachable from \(host)"
        case .rateLimited:       return "GitHub is rate-limiting"
        case .turnedOff:         return "Auto mode was turned off"
        case .ciNotGreen:        return "Checks are not green"
        case .identityChanged:   return "The GitHub account changed"
        case .unknown, nil:      return "Not posted"
        }
    }
    /// The Mac sends no result per PR, so the line does not claim that none was approved.
    static func perriBatchNotPosted(_ count: Int, reason: String) -> String {
        "Not all \(count) PRs were approved · \(reason) · Check them on GitHub: some may have been approved"
    }
    /// Why the last answer to a decision that is open again was not posted; nil for one that does not reopen it.
    static func perriTryAgain(_ why: PerriDeviceNotPosted, host: String) -> String? {
        switch why {
        case .githubUnreachable, .identityChanged:
            return "Not posted: \(perriNotPosted(why, host: host)) · try again"
        case .rateLimited:
            return "Not posted: \(perriNotPosted(why, host: host)) · try again later"
        default:
            return nil
        }
    }

    /// The words of a refused answer.
    public static func perriDecisionRefusal(_ reason: ActRefusalReason?, host: String, device: String) -> String {
        switch reason {
        case .decisionChanged:  return "This decision changed: look again"
        case .decisionStale:    return perriStale
        case .notOpen:          return perriNotOpen
        case .notAnswerable:    return ReasonPhrases.answerOn(host: host)
        case .perriOff:         return perriSwitchedOff(host: host)
        case .perriUnavailable: return perriNotSetUp(host: host)
        case .clockSkew:        return "Check the date and time on \(device)"
        case .expired:          return approvalExpired
        case .rateLimited:      return "Too many actions, wait a moment"
        case .mayHaveReached:   return "It may have reached \(host). Check there before answering again."
        case .focusClosed:      return staysOnHost(host)
        default:                return text(for: NotSentReason(refusal: reason), host: host, device: device)
        }
    }
}

// MARK: - Perri's auto mode

extension ActCopy {
    public static let perriAutoTurnOn = "Turn on…"
    public static let perriAutoKeepOn = "Keep it on"
    public static let perriAutoTurnOff = "Turn off"
    public static func perriAutoTurnOnSpoken(host: String) -> String { "Turn on Perri's auto mode on \(host)" }
    public static func perriAutoKeepOnSpoken(host: String) -> String { "Keep Perri's auto mode on on \(host)" }
    public static func perriAutoTurnOffSpoken(host: String) -> String { "Turn off Perri's auto mode on \(host)" }

    static let perriAutoOff = "Auto mode off"
    static let perriAutoTurningOff = "Turning off…"
    static let perriAutoTurningOn = "Turning on…"
    static let perriAutoKeepingOn = "Keeping it on…"

    static func perriAutoOn(posted: Int, last: String?) -> String {
        "\(PerriAutoCopy.on) · \(posted) posted · last \(last ?? "none yet")"
    }
    static func perriAutoTurnsOff(at time: String) -> String { "Turns off \(time) unless you keep it on" }
    static func perriAutoWas(on: Bool, host: String) -> String {
        "Auto mode was \(on ? "on" : "off") when \(host) was last seen"
    }
    static func perriAutoUnavailable(host: String) -> String { "Auto mode is not available on \(host)" }
    static func perriAutoUnreadable(host: String) -> String { "Auto mode can't be read here: look at \(host)" }

    static func perriAutoTurnOnAt(_ host: String) -> String { "Turn it on at \(host)" }
    static func perriAutoTurnOnAtFirst(_ host: String) -> String { "Turn it on at \(host) first" }
    static func perriAutoKeepOnAt(_ host: String) -> String { "Keep it on at \(host)" }
    static func perriAutoTurnOffAt(_ host: String) -> String { "Turn it off at \(host)" }
    static func perriAutoNotAvailable(_ host: String) -> String { "Not available on \(host)" }
    static let perriAutoNotFromHere = "Not from this device"

    /// Why it was not turned on or kept on.
    static func perriAutoRefusal(_ reason: ActRefusalReason?, host: String, device: String) -> String {
        switch reason {
        case .scopeChanged:       return "The rules changed: look again"
        case .notConfiguredAtMac: return perriAutoTurnOnAtFirst(host)
        case .autoUnavailable:    return perriAutoNotAvailable(host)
        case .egressMetadata:     return perriAutoTurnOnAt(host)
        case .kindNotAllowed:     return perriAutoNotFromHere
        case .perriOff:           return perriSwitchedOff(host: host)
        case .perriUnavailable:   return perriNotSetUp(host: host)
        case .notAccepted:        return notAccepted(host: host, device: device)
        case .clockSkew:          return "Check this \(device)'s date and time"
        case .rateLimited:        return "Too many actions, wait a moment"
        case .expired:            return approvalExpired
        case .mayHaveReached:     return "No answer from \(host): look at it there"
        default:                  return text(for: NotSentReason(refusal: reason), host: host, device: device)
        }
    }

    /// Why it was not turned off. nil is no answer.
    static func perriAutoOffRefusal(_ reason: ActRefusalReason?, host: String) -> String {
        switch reason {
        case .hostUnreachable: return "\(host) is not reachable: turn it off at the Mac"
        case .kindNotAllowed:  return perriAutoNotFromHere
        default:               return "Not turned off: turn it off at \(host)"
        }
    }
}

// MARK: - A new session on a Mac

extension ActCopy {
    public static let newSession = "New session"
    public static let newSessionCreate = "Create"
    public static let newSessionTryAgain = "Try again"
    public static let newSessionLoading = "Loading choices…"
    public static let newSessionNoAnswer = "No answer. Check Sessions before trying again."
    public static func newSessionStartedNotListed(host: String) -> String {
        "Started on \(host). Look for it under Sessions."
    }
    public static let newSessionNotSent = "Not sent: \(noConnection)"
    public static let newSessionNoMac = "No Mac can start a session from this device right now."
    public static func newSessionWentAway(_ field: NewSessionForm.Field) -> String {
        switch field {
        case .agent:   return "The agent you chose is no longer offered"
        case .project: return "The project you chose is no longer offered"
        case .model:   return "The model you chose is no longer offered"
        case .effort:  return "The effort you chose is no longer offered"
        }
    }
    public static let newSessionTruncated = "The Mac has more than it can list here."
    /// The system prompt of the sheet that opens an Act session for a Create.
    public static func newSessionReason(host: String) -> String { "Start a session on \(host)" }
    public static func newSessionTimedOut(host: String) -> String { "No answer from \(host)" }
    public static func newSessionsOff(host: String) -> String { "New sessions from devices is off on \(host)" }
    public static func newSessionNotFromDevices(host: String) -> String { "\(host) doesn't take sessions from devices" }
    public static func newSessionNoAgents(host: String) -> String { "\(host) has no agents to offer" }
    public static func newSessionNoChoices(host: String) -> String { "\(host) didn't offer any choices" }

    /// Why a Create was refused.
    public static func newSessionRefusal(_ reason: ActRefusalReason?, host: String, device: String) -> String {
        switch reason {
        case .sessionsOff:           return newSessionsOff(host: host)
        case .choicesChanged:        return "The choices on \(host) changed. Check them and create again."
        case .startFailed:           return "\(host) couldn't start the session"
        case .rateLimited:           return "Too many new sessions, wait a moment"
        case .notAccepted, .badProof: return notAccepted(host: host, device: device)
        case .revoked, .notAct:      return revokedOnThisDevice
        case .kindNotAllowed:        return "This \(device) can't start sessions"
        case .egressMetadata:        return newSessionNotFromDevices(host: host)
        case .hostUnreachable:       return hostUnreachable(host)
        case .expired:               return "Expired, try again"
        case .clockSkew:             return clockOff(host: host)
        case .malformed:             return "\(host) couldn't read the request"
        case .sessionEnded:          return "The session ended on \(host) as it started"
        case .mayHaveReached:        return newSessionNoAnswer
        default:                     return "\(host) didn't start the session."
        }
    }
}
