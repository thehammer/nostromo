import Combine
import Foundation

/// What the model needs of the daemon connection. `NostromodClient` is the real one; tests pass a fake.
/// Every verb goes over the existing Unix socket to the local daemon (which relays to the primary).
protocol DeviceAdminTransport: AnyObject {
    func devicePairStart(requestId: String)
    func devicePairCancel(requestId: String, pairingId: String)
    func deviceList(requestId: String)
    func deviceRevoke(requestId: String, device: String)
    /// Step 1 of the Act grant (`act`) or its withdrawal (`watch`).
    func deviceSetTier(requestId: String, device: String, tier: String)
    /// The verbs below go to this Mac's own daemon with the connection's operator nonce. False: nothing was
    /// sent (no nonce, no connection, or an older daemon).
    @discardableResult func deviceActAccept(requestId: String, deviceId: String, keyId: String, accept: Bool) -> Bool
    @discardableResult func deviceActAcceptancesGet(requestId: String) -> Bool
    @discardableResult func deviceActivityQuery(requestId: String) -> Bool
    @discardableResult func focusDeviceSendSet(requestId: String, tag: String, open: Bool) -> Bool
    /// "Approvals from devices" (`device_approvals_v1`): same rule, and false for a daemon without the feature.
    @discardableResult func deviceApprovalsSet(requestId: String, enabled: Bool) -> Bool
    @discardableResult func deviceApprovalsGet(requestId: String) -> Bool
    /// "Decisions from devices" (`device_decisions_v1`): the same, for a decision a session is asking.
    @discardableResult func deviceDecisionsSet(requestId: String, enabled: Bool) -> Bool
    @discardableResult func deviceDecisionsGet(requestId: String) -> Bool
    /// Whether the connected daemon advertised `device_decisions_v1`.
    var supportsDeviceDecisions: Bool { get }
    /// "Perri from devices" (`device_perri_v1`): the same rule, for starting Perri's review and answering her
    /// decisions from an accepted device.
    @discardableResult func devicePerriSet(requestId: String, enabled: Bool) -> Bool
    @discardableResult func devicePerriGet(requestId: String) -> Bool
    /// Whether the connected daemon advertised `device_perri_v1`.
    var supportsDevicePerri: Bool { get }
    /// "New sessions from devices" (`device_sessions_v1`): the same rule, for starting a session on this Mac.
    @discardableResult func deviceSessionsSet(requestId: String, enabled: Bool) -> Bool
    @discardableResult func deviceSessionsGet(requestId: String) -> Bool
    /// Whether the connected daemon advertised `device_sessions_v1`.
    var supportsDeviceSessions: Bool { get }
    /// Apple TV verbs (primary only; a satellite's daemon answers `tv_on_primary` to the request verbs and
    /// `tv_levels_on_primary` to the profile verbs).
    func deviceTvRequests(requestId: String)
    func deviceTvApprove(requestId: String, code: String)
    func deviceTvDeny(requestId: String, code: String)
    func deviceTvProfile(requestId: String, device: String)
    /// `tag` nil: the host's level. `level` nil: restore the host default, or clear the focus override.
    func deviceTvSetLevel(requestId: String, device: String, host: String, tag: String?, level: String?)
}

/// Defaults so a transport that predates the Act verbs (a test double) still conforms: it sends nothing.
extension DeviceAdminTransport {
    func deviceSetTier(requestId: String, device: String, tier: String) {}
    func deviceActAccept(requestId: String, deviceId: String, keyId: String, accept: Bool) -> Bool { false }
    func deviceActAcceptancesGet(requestId: String) -> Bool { false }
    func deviceActivityQuery(requestId: String) -> Bool { false }
    func focusDeviceSendSet(requestId: String, tag: String, open: Bool) -> Bool { false }
    func deviceApprovalsSet(requestId: String, enabled: Bool) -> Bool { false }
    func deviceApprovalsGet(requestId: String) -> Bool { false }
    func deviceDecisionsSet(requestId: String, enabled: Bool) -> Bool { false }
    func deviceDecisionsGet(requestId: String) -> Bool { false }
    var supportsDeviceDecisions: Bool { false }
    func devicePerriSet(requestId: String, enabled: Bool) -> Bool { false }
    func devicePerriGet(requestId: String) -> Bool { false }
    var supportsDevicePerri: Bool { false }
    func deviceSessionsSet(requestId: String, enabled: Bool) -> Bool { false }
    func deviceSessionsGet(requestId: String) -> Bool { false }
    var supportsDeviceSessions: Bool { false }
    func deviceTvRequests(requestId: String) {}
    func deviceTvApprove(requestId: String, code: String) {}
    func deviceTvDeny(requestId: String, code: String) {}
    func deviceTvProfile(requestId: String, device: String) {}
    func deviceTvSetLevel(requestId: String, device: String, host: String, tag: String?, level: String?) {}
}

extension NostromodClient: DeviceAdminTransport {}

/// Every sentence the device windows show. One place, so the Q2 rule (nothing mentions mail,
/// calendar or todos except the one Pair-window line) can be checked by a scan.
enum DeviceAdminCopy {
    static let sharingLine = "Mail, calendar and todos aren't shared from your Macs in this version."
    static let unreachable = "Can't reach your Nostromo server, so this Mac can't make a pairing code right now."
    static let unreachableList = "Can't reach your Nostromo server."
    static let lostConnection = "Lost the connection to your Nostromo server, so this code no longer works."
    static let waitingForServer = "Waiting for the server\u{2026}"
    static let expired = "This code expired"
    static let lockedOut = "Too many wrong attempts. This code is no longer valid"
    static let saveFailed = "The device paired but couldn't be saved. Make a new code and try again."
    static let issueFailed = "Couldn't make a pairing code. Try again."
    static let approvalsNeedsDaemon = "Needs an updated Nostromo daemon"
    static let approvalsNeedsClick = "Turn this on with a click on this Mac"
    static let approvalsCantSend = "Not saved: the daemon could not be reached"
    static let approvalsNotConnected = "Not connected to the daemon"
    /// A refused read: nothing was being saved, so this never says "Not saved".
    static let approvalsCantRead = "Couldn't check this setting. Try again in a moment."
    static let decisionsExplanation = "An accepted iPhone or iPad may answer this Mac's decisions, with Face ID."
    static let perriExplanation =
        "Lets your accepted iPhone or iPad start Perri's review here and post her reviews to GitHub as you."
    static let sessionsExplanation =
        "Lets your accepted iPhone or iPad start a session on this Mac, in one of your projects or with no codebase."
    static let sessionsWorkMac = "This doesn't apply to a work Mac: devices can't start sessions on it."
    static let approvalsExplanation = "Applies to this Mac only. A device can Allow once or Deny a request waiting in a "
        + "session it can send to; Allow asks for Face ID each time. A device can only Deny remote and production "
        + "commands, changes to Claude or Nostromo settings, text with hidden characters, text too long to show in "
        + "full, and secrets. Off by default."
    static let readOnly = "Changes are turned off on this Mac."
    static let off = "Device management is turned off on this Mac."
    static let wasConnected = "Disconnected just now"
    static let wasNotConnected = "Wasn't connected. It will be refused the next time it tries."
    static let replaced = "Replaced by re-pairing"
    static let notAUserAction = "That didn't come from a click or key press in this window, so nothing was sent. Try again."

    static func pairingOff(pairFrom: [String]) -> String {
        let command = "run `nostromo device pair` on your server."
        guard let host = pairFrom.first else { return "Pairing new devices is turned off on this Mac. Pair by running `nostromo device pair` on your server." }
        return "Pairing new devices is turned off on this Mac. Pair from \(host) or \(command)"
    }

    static func revokeConfirmation(name: String) -> String {
        "Revoke \(name)? It will be disconnected immediately and will need to pair again."
    }

    static func paired(name: String) -> String { "Paired: \(name)" }
    static func secured(name: String) -> String {
        "Secured \u{201C}\(name)\u{201D}. Its token was replaced over the encrypted connection."
    }
    /// Under a device row whose replaced token was used: after the device was secured, or (a device that was never
    /// secured) a pending token that was replaced.
    static func oldTokenSeen(at date: Date, secured: Bool) -> String {
        let when = date.formatted(date: .abbreviated, time: .shortened)
        let which = secured ? "\(when), after it was secured" : "\(when). It was replaced before this device was secured"
        return "An old token for this device was used \(which). If it still works, nothing "
            + "to do; if it stopped working, remove it and pair it again."
    }

    // MARK: Act (device actions)

    static let notConfirmed = "Not confirmed in 10 minutes"
    static let contested = "Two devices answered: raise again"
    static let badProofs = "Confirmation failed three times: raise again"
    static let stopAccepting = "Stop accepting"
    static let activityEmpty = "No device activity in the last 35 days."
    static let cantAcceptHere = "This Mac can't take that right now. Reopen the window and try again."

    static func allowToAct(name: String) -> String { "Allow \(name) to act" }
    static func stopActing(name: String) -> String { "Stop \(name) acting" }
    static func canAct(fingerprint: String?) -> String {
        "Can act" + (fingerprint.map { " \u{00B7} Key \($0)" } ?? "")
    }

    static func waitingToConfirm(name: String, remaining: TimeInterval) -> String {
        let s = max(0, Int(remaining.rounded(.up)))
        return "Waiting for \(name) to confirm with Face ID \u{00B7} \(s / 60):" + String(format: "%02d", s % 60) + " left"
    }

    static func canSendHere(_ names: [String]) -> String {
        switch names.count {
        case 0: return ""
        case 1: return "\(names[0]) can send here"
        default: return names.joined(separator: ", ") + " can send here"
        }
    }

    static func letSend(name: String, host: String) -> String { "Let \(name) send to sessions on \(host)" }
    static func key(_ fingerprint: String) -> String { "Key \(fingerprint)" }
    static let checkKey = "check it matches Settings \u{203A} Sending on the iPhone"
    static func similarName(_ other: String) -> String {
        "Its name is close to \(other), another device you have paired. Check the key before you accept."
    }

    /// What the Device activity table calls `entry`'s kind: a sent message that carried pictures says how
    /// many and how big ("Sent a message with 1 picture (240 KB)"); never what was in them.
    static func activityKind(_ entry: DeviceActivityEntryWire) -> String {
        guard entry.kind == "sent_message", entry.imageCount > 0 else { return activityKind(entry.kind) }
        let noun = entry.imageCount == 1 ? "picture" : "pictures"
        let size = ByteCountFormatter.string(fromByteCount: entry.imageBytes, countStyle: .file)
        return "Sent a message with \(entry.imageCount) \(noun) (\(size))"
    }

    /// What the Device activity table calls an entry's kind.
    static func activityKind(_ kind: String) -> String {
        switch kind {
        case "sent_message": return "Sent a message"
        case "answered_question": return "Answered a question"
        case "approved_request": return "Approved a request"
        case "denied_request": return "Denied a request"
        case "answered_decision": return "Answered a decision"
        case "stopped_turn": return "Stopped a turn"
        case "refused_action": return "Refused an action"
        case "status": return "Checked status"
        case "added_watch": return "Added an Apple Watch"
        case "started_session": return "Started a session"
        case "changed_review_queue": return "Changed the review queue"
        case "started_review": return "Started Perri's review"
        case "approved_pr": return "Approved a PR"
        case "requested_changes": return "Requested changes on a PR"
        case "left_review": return "Left a review for this Mac"
        case "auto_mode_on": return "Turned on Perri's auto mode"
        case "auto_mode_reconfirmed": return "Kept Perri's auto mode on"
        case "auto_mode_off": return "Turned off Perri's auto mode"
        case "auto_mode_tripped": return "Auto mode turned itself off"
        case "auto_mode_lapsed": return "Auto mode lapsed"
        case "auto_posted": return "Posted a review in auto mode"
        case "auto_skipped_own_pr": return "Not auto-reviewed: authored by you"
        default: return kind
        }
    }

    /// Every result (`ActState`) the daemon can write, in words. The test that reads the daemon's enum fails
    /// when one is missing here, so a new one cannot fall through to a wrong sentence.
    static let resultWords: [String: String] = [
        "received": "Received",
        "queued": "Queued",
        "delivered": "Delivered",
        "taken_back": "Taken back",
        "stopped": "Stopped",
        "not_running": "Nothing was running",
        "refused": "Refused",
        "answered": "Answered",
        "answered_elsewhere": "Answered elsewhere",
        "lost": "Lost: the text may have gone in. Check the session before sending it again",
        "run_started": "Review started",
        "run_in_progress": "A review was already running",
        "session_started": "Session started",
        "unknown": "Not known",
    ]

    /// Every reason (`ActRefusal`) the daemon can write, in words. The result says what happened to the
    /// action (refused, dropped, lost); the reason says why. `may_have_reached` is NOT a refusal: it comes
    /// with `lost`, and means the text may have gone in.
    static let reasonWords: [String: String] = [
        "not_act": "not allowed to act",
        "revoked": "device revoked",
        "not_accepted": "not accepted on this Mac",
        "bad_proof": "bad signature",
        "expired": "too old",
        "clock_skew": "clock off",
        "rate_limited": "too many",
        "host_unreachable": "the Mac could not be reached",
        "egress_metadata": "this Mac may not be driven from a device",
        "focus_closed": "focus closed to devices",
        "not_answerable": "not a question a device can answer",
        "too_long": "too long",
        "slash_command": "slash command",
        "file_mention": "file mention",
        "stopped_on_host": "stopped on this Mac",
        "session_ended": "session ended",
        "may_have_reached": "the text may have gone in",
        "malformed": "not a valid request",
        "approvals_off": "Approvals from devices are turned off on this Mac",
        "decisions_off": "Decisions from devices are turned off on this Mac",
        "request_changed": "The request changed before it was answered",
        "timed_out": "The answer came too late",
        "deny_only": "This kind of request can only be denied from a device",
        "not_pending": "The request was no longer waiting",
        "too_many_images": "too many pictures",
        "image_too_large": "picture too large",
        "image_unreadable": "picture could not be read",
        "perri_off": "The review queue is not running on this Mac",
        "not_found": "That pull request is not in the review queue",
        "no_effect_on_checks": "The pull request is waiting on its checks, so there was nothing to change",
        "perri_unavailable": "Perri is not set up here",
        "decision_changed": "The decision changed",
        "decision_stale": "The PR changed since Perri read it",
        "not_open": "The decision is no longer open",
        "auto_unavailable": "Auto mode is not available here",
        "scope_changed": "Auto mode's rules changed",
        "not_configured_at_mac": "Turn auto mode on at this Mac first",
        "kind_not_allowed": "Not from this kind of device",
        "sessions_off": "New sessions from devices are turned off on this Mac",
        "choices_changed": "What was chosen is no longer on offer",
        "start_failed": "The session could not be started",
        "unknown": "a reason this version does not know",
    ]

    /// The Device activity kinds of Perri from devices: their `perri_off` is the "Perri from devices" switch,
    /// not the review queue.
    static let perriFromDevicesKinds: Set<String> = ["started_review", "approved_pr", "requested_changes", "left_review",
                                                     "auto_mode_on", "auto_mode_reconfirmed"]
    static let perriFromDevicesOff = "Perri from devices is off"

    /// `reason` in words, for an entry of `kind`.
    static func reasonWord(_ reason: String, kind: String) -> String {
        if reason == "perri_off", perriFromDevicesKinds.contains(kind) { return perriFromDevicesOff }
        return reasonWords[reason] ?? reason.replacingOccurrences(of: "_", with: " ")
    }

    /// The result or refusal reason, in words. The RESULT decides the verb ("Refused", "Dropped", "Lost");
    /// the reason follows. A `suppressed` count is more refusals on a refusal line, and more reads on a
    /// status line.
    static func activityResult(_ entry: DeviceActivityEntryWire) -> String {
        var text = ""
        let reason = entry.reason.map { reasonWord($0, kind: entry.kind) }
        let result = entry.result.map { resultWords[$0] ?? $0.replacingOccurrences(of: "_", with: " ").capitalized }
        switch (entry.result, entry.reason) {
        case ("lost"?, _), (_, "may_have_reached"?):
            text = resultWords["lost"] ?? ""
        case (_, let r?) where r == "stopped_on_host" || r == "session_ended":
            text = "Dropped: " + (reason ?? "")
        case (_, _?):
            text = "Refused: " + (reason ?? "")
        case (_?, nil):
            text = result ?? ""
        case (nil, nil):
            break
        }
        if entry.suppressed > 0 {
            let noun = entry.kind == "status" ? "more checks" : "more refused"
            text += (text.isEmpty ? "" : " ") + "(+\(entry.suppressed) \(noun))"
        }
        return text
    }

    // MARK: Refusals of the acceptance verbs, the focus switch and the activity query

    static func acceptRefused(_ reason: String, name: String) -> String {
        switch reason {
        case "key_changed":
            return "\(name)'s key changed after you looked at it, so nothing was accepted. Check the new key below before you accept."
        case "not_in_roster":
            return "\(name) is not on your server's list of devices any more, so nothing was accepted."
        case "not_accepted":
            return "\(name) is not accepted on this Mac, so there was nothing to stop."
        default:
            return refusedGeneric(reason, doing: "change who this Mac accepts")
        }
    }

    /// Accepted in memory; the save failed. It holds until the daemon restarts, then the old answer returns.
    static func acceptNotSaved(name: String, accepting: Bool) -> String {
        accepting
            ? "\(name) is accepted, but this Mac could not save that. It holds only until the daemon restarts; after that \(name) must be accepted again."
            : "\(name) is not accepted right now, but this Mac could not save that. It holds only until the daemon restarts; after that \(name) is accepted again, unless you stop it again once the disk has room."
    }

    static func focusSwitchRefused(_ reason: String) -> String {
        refusedGeneric(reason, doing: "switch device messages for this focus")
    }

    static func focusNotSaved(open: Bool) -> String {
        open
            ? "Device messages are on for this focus, but this Mac could not save that. It holds only until the daemon restarts; after that they are off again."
            : "Device messages are off for this focus, but this Mac could not save that. It holds only until the daemon restarts; after that they are on again unless you switch them off again once the disk has room."
    }

    // MARK: Apple TV

    static let tvWrongCode = "That code doesn't match. Check the TV."
    static let tvGone = "That request is gone. It may have expired or been closed."
    static let tvSaveFailed = "The code was right but the Apple TV couldn't be saved. Try again."
    static let tvLevelNotChanged = "Not changed: the TV still shows what it showed before. Try again."
    static let tvLevelNotSaved = "The change is in effect now but couldn't be saved, so it is undone when the daemon restarts. Try again."
    static let tvFailed = "Couldn't finish that. Try again."
    static let tvKeyFallback = "The Server key isn't available on this Mac right now. Run `nostromo tls show` on this server "
        + "and check the TV shows the same key."
    static let tvKeyCompared = "I compared the key with the TV"
    static let tvCodeHint = "Approve and Deny both need the code on the TV's screen."
    static let tvApproveHint = "Compare the Server key before approving"
    static let tvNotConnected = "Not connected"
    static let tvLevelsOnPrimary = "Set Apple TV levels on the primary."

    static func tvRequestTitle(name: String) -> String { "Apple TV \u{201C}\(name)\u{201D}" }
    static func tvExpires(until expiresAt: Date, now: Date = Date()) -> String {
        guard expiresAt > now else { return "Expired" }
        return "expires in \(Int((expiresAt.timeIntervalSince(now) / 60).rounded(.up))) min"
    }
    static func tvCheckKey(_ fingerprint: String?) -> String {
        fingerprint.map { "Check the TV shows \(serverKey($0))" } ?? tvKeyFallback
    }
    static func tvLevelLabel(_ level: String) -> String {
        switch level {
        case "hidden": return "Hidden"
        case "counts": return "Counts"
        case "names": return "Names"
        case "details": return "Details"
        default: return level.capitalized
        }
    }

    static let tryAgain = "Try again"
    static let stopping = "Stopping\u{2026}"

    /// `Server key 4F2A 91C3 7B10 E5D2` (non-breaking spaces in the fingerprint).
    static func serverKey(_ fingerprint: String) -> String {
        "Server key \(fingerprintText(fingerprint))"
    }

    /// The Devices screen's header line for this Mac's link to the primary, or nil for none. The satellite does
    /// not know the primary's name, so it is "the primary".
    static func uplinkSecurityLine(_ state: UplinkSecurityStateWire) -> String? {
        switch state.uplinkSecurity {
        case .pinned:
            return state.serverFingerprint.map(serverKey)
        case .publicRoots:
            return "This Mac's link to the primary is checked against public certificate authorities, not a pinned key."
        case .plaintext:
            return "This Mac's link to the primary is not secure. Run `nostromo uplink secure`."
        case .keyChanged:
            let now = state.seenFingerprint.map { " (now \(fingerprintText($0)))" } ?? ""
            return "The primary's server key changed\(now). Don't pair or secure devices until you check `nostromo tls show` on the primary."
        case .secureLinkNeeded:
            return "The primary now needs a secure link. Run `nostromo device pair --satellite \(state.host)` on the primary and the `uplink secure` line it prints here."
        case .restartNeeded:
            return "This Mac's link was secured. Restart nostromd to use it."
        case .resecureNeeded:
            return "This Mac's link was only half secured: its config still says ws://. Run `nostromo uplink secure` again with a new code from `nostromo device pair --satellite \(state.host)` on the primary."
        case .configRefused:
            return "This Mac's [uplink] settings are refused, so it doesn't connect to the primary: a pin needs a wss:// url, and the pin must be the sha256/… line from `nostromo tls show` on the primary. Fix config.toml and restart nostromd; `nostromo uplink status` says which."
        case .rotationIncomplete:
            return "Securing this Mac's link didn't finish. Run `uplink secure` again with a new code from the primary."
        case .unknown:
            return nil
        }
    }

    /// `4F2A 91C3 7B10 E5D2` with non-breaking spaces, so a narrow window never splits a group of four.
    static func fingerprintText(_ fingerprint: String) -> String {
        fingerprint.replacingOccurrences(of: " ", with: "\u{00A0}")
    }

    /// An accepted device is accepted on THIS Mac only: the next satellite has its own list.
    static func acceptedOn(host: String) -> String {
        "Accepted on \(host). Another satellite needs its own acceptance."
    }

    /// This Mac's short host name, read once from the kernel (`gethostname`, no name lookup), so drawing a
    /// row never waits on the network.
    static let thisHostName: String = {
        var buffer = [CChar](repeating: 0, count: 256)
        guard gethostname(&buffer, buffer.count) == 0 else { return "this Mac" }
        let full = String(cString: buffer)
        return full.split(separator: ".").first.map(String.init).flatMap { $0.isEmpty ? nil : $0 } ?? "this Mac"
    }()
    static let activityNotAvailable = "Device activity is not available on this Mac."
    static let activityCouldNotRead = "Couldn't read the device activity. What is shown may be out of date."

    static func activityRefused(_ reason: String) -> String {
        switch reason {
        case "not_available": return activityNotAvailable
        default: return activityCouldNotRead
        }
    }

    private static func refusedGeneric(_ reason: String, doing: String) -> String {
        switch reason {
        case "not_permitted": return "This Mac would not let this window \(doing): only Nostromo's own window may. Reopen Nostromo and try again."
        case "not_a_satellite": return "This Mac is not one of your satellites, so it does not take messages from devices. There is nothing to change here."
        case "not_available": return "Device messages are not available on this Mac right now, so nothing was changed."
        default: return "This Mac could not \(doing) (\(reason.replacingOccurrences(of: "_", with: " "))). Nothing was changed."
        }
    }

    /// The unavailable sentence for a state where no code can be made.
    static func blocked(_ availability: DeviceAdminModel.Availability, pairFrom: [String]) -> String {
        switch availability {
        case .available: return ""
        case .serverUnreachable, .daemonNotRunning: return unreachable
        case .revokeOnly: return pairingOff(pairFrom: pairFrom)
        case .readOnly: return readOnly
        case .off: return off
        }
    }

    static func countdown(until expiresAt: Date, now: Date = Date()) -> String {
        let s = max(0, Int(expiresAt.timeIntervalSince(now).rounded(.up)))
        return "Expires in \(s / 60):" + String(format: "%02d", s % 60)
    }

    /// `123456` → `123 456`.
    static func groupedCode(_ code: String) -> String {
        stride(from: 0, to: code.count, by: 3).map { i -> String in
            let start = code.index(code.startIndex, offsetBy: i)
            return String(code[start..<code.index(start, offsetBy: min(3, code.count - i))])
        }.joined(separator: " ")
    }

    static func lastSeen(_ device: DeviceSummary, now: Date = Date()) -> String {
        if device.connected { return "Connected now" }
        guard let seen = device.lastSeenAt else { return "Never connected" }
        let f = RelativeDateTimeFormatter()
        f.unitsStyle = .full
        return "Last seen " + f.localizedString(for: seen, relativeTo: now)
    }

    static func revokedLabel(_ device: DeviceSummary, now: Date = Date()) -> String {
        if device.revokedBy == "replaced" { return replaced }
        guard let at = device.revokedAt else { return "" }
        let f = RelativeDateTimeFormatter()
        f.unitsStyle = .full
        return "Revoked " + f.localizedString(for: at, relativeTo: now)
    }
}

/// A pairing the daemon issued to this model. Never printed: `description` hides the code.
struct DevicePairingInfo: Equatable, CustomStringConvertible, CustomDebugStringConvertible {
    let pairingId: String
    let code: String
    let serverUrl: String
    let expiresAt: Date
    /// Shown under the code as `Server key …` when the daemon sent it.
    var serverFingerprint: String? = nil
    var description: String { "DevicePairingInfo(<redacted>)" }
    var debugDescription: String { description }
}

/// What one Apple TV request row may do. A decision needs the six digits, an open request and none already
/// on its way; approving also needs a Server key to compare with, or the person's word that they compared it.
struct TvRequestControls: Equatable {
    let expired: Bool
    /// No key to show on this Mac: the row asks the person to say they compared it.
    let asksKeyComparison: Bool
    let canDeny: Bool
    let canApprove: Bool

    init(expiresAt: Date, now: Date, code: String, canAct: Bool, pending: Bool, fingerprint: String?, compared: Bool) {
        expired = expiresAt <= now
        asksKeyComparison = fingerprint == nil
        canDeny = canAct && !expired && !pending && code.count == 6
        canApprove = canDeny && (!asksKeyComparison || compared)
    }
}

/// Device administration as the Mac app shows it: the device list, and the one pairing session the Pair
/// window runs. Holds no wire detail; the daemon relays to the primary, and refusals arrive as frames.
final class DeviceAdminModel: ObservableObject {

    enum Availability: Equatable {
        case available, serverUnreachable, daemonNotRunning, revokeOnly, readOnly, off
    }

    enum PairState: Equatable {
        case idle
        case issuing
        case showing(DevicePairingInfo)
        case paired(name: String)
        /// A paired device used the code to replace its token over TLS.
        case secured(name: String)
        case expired
        case lockedOut
        case connectionLost
        /// The code was redeemed but the device could not be saved.
        case failed
        /// The primary or the daemon refused to make a code (or the pairing ended in a way this build does
        /// not know): the generic "couldn't make a pairing code" sentence.
        case issueFailed
        /// No code can be made; the window says why, from `adminAvailability`.
        case blocked
    }

    @Published private(set) var devices: [DeviceSummary] = []
    @Published private(set) var hasList = false
    @Published private(set) var level: DeviceAdminLevelWire?
    /// This Mac's link to the primary, when this Mac is a satellite (its daemon says; nil on a primary).
    @Published private(set) var uplinkSecurity: UplinkSecurityStateWire?
    @Published private(set) var connected = false
    @Published private(set) var devicesSupported = false
    /// Whether the daemon advertised `device_approvals_v1`.
    @Published private(set) var approvalsSupported = false
    /// Whether this Mac lets an accepted device answer a held request, as the daemon last said. Nil: unknown.
    /// It changes only on a `device_approvals_state` frame; a click never flips it.
    @Published private(set) var approvalsFromDevices: Bool?
    /// The line under the switch after a refusal or a failed save.
    @Published private(set) var approvalsNotice: String?
    /// The request id of this connection's `device_approvals_get`: a refusal of that one is a refused read.
    private var approvalsReadId: String?
    /// Whether the daemon advertised `device_decisions_v1`.
    @Published private(set) var decisionsSupported = false
    /// "Decisions from devices", as the daemon last said. Nil: unknown. Only a `device_decisions_state` frame changes it.
    @Published private(set) var decisionsFromDevices: Bool?
    @Published private(set) var decisionsNotice: String?
    private var decisionsReadId: String?
    /// Whether the daemon advertised `device_perri_v1`.
    @Published private(set) var perriSupported = false
    /// "Perri from devices", as the daemon last said. Nil: unknown. Only a `device_perri_state` frame changes it.
    @Published private(set) var perriFromDevices: Bool?
    @Published private(set) var perriNotice: String?
    private var perriReadId: String?
    /// Whether the daemon advertised `device_sessions_v1`.
    @Published private(set) var sessionsSupported = false
    /// "New sessions from devices", as the daemon last said. Nil: unknown. Only a `device_sessions_state` frame changes it.
    @Published private(set) var sessionsFromDevices: Bool?
    @Published private(set) var sessionsNotice: String?
    private var sessionsReadId: String?
    @Published private(set) var lastError: String?
    /// Why the last Pair or Revoke press sent nothing (it was not a person's own input); nil otherwise.
    @Published private(set) var gestureNotice: String?
    @Published private(set) var pair: PairState = .idle
    /// Per-device text after a revoke, keyed by device id.
    @Published private(set) var revokeStatus: [String: String] = [:]
    /// This Mac's daemon's devices waiting for acceptance and accepted (nil until it answers).
    @Published private(set) var acceptances: DeviceActAcceptancesWire?
    /// The Device activity log, newest first.
    @Published private(set) var activity: [DeviceActivityEntryWire] = []
    /// Show only this device's activity (a device id); nil shows all.
    @Published var activityFilter: String?
    /// Focus tags whose device messages are switched off here (as this connection's daemon last said).
    @Published private(set) var closedFocuses: Set<String> = []
    /// Whether this connection's daemon has sent its `FocusDeviceGates` yet. Until it has, nothing is known
    /// about which focuses are switched off, and a Mac with no acceptance store (Tokyo, a work Mac, an older
    /// daemon) never sends one: the per-focus switch is then not offered at all.
    @Published private(set) var gatesReceived = false
    /// Devices (by name) attached to a focus and accepted here, by focus tag.
    @Published private(set) var presence: [String: [String]] = [:]
    /// Why the last Accept or Stop accepting sent nothing; nil otherwise.
    @Published private(set) var acceptNotice: String?
    /// What the last Accept or Stop accepting of each device came to when the daemon refused it or could not
    /// save it, keyed by device id. Cleared by the next attempt for that device, or when the connection drops.
    @Published private(set) var acceptNotices: [String: ActNotice] = [:]
    /// The same for the per-focus switch, by focus tag.
    @Published private(set) var focusNotices: [String: ActNotice] = [:]
    /// Whether the Device activity list was read, and if not why.
    @Published private(set) var activityLoad: ActivityLoad = .notAsked
    /// How each device's last raise ended, until it is raised again: lapsed or contested.
    @Published private(set) var raiseOutcome: [String: RaiseOutcome] = [:]

    /// Open Apple TV pairing requests on the primary (name and time left; never the code).
    @Published private(set) var tvRequests: [DeviceTvRequestWire] = []
    /// Each Apple TV's disclosure profile as the daemon last said, by device id.
    @Published private(set) var tvProfiles: [String: DeviceTvProfileWire] = [:]
    /// The line under the TV requests after a refusal; nil otherwise.
    @Published private(set) var tvNotice: String?
    /// Why the last level change for an Apple TV did not happen, by device id.
    @Published private(set) var tvProfileNotices: [String: String] = [:]
    /// The daemon said Apple TVs are handled on the primary, so this Mac is a satellite.
    @Published private var tvNotPrimary = false
    /// Approvals and denials sent and not yet answered: request id to code.
    @Published private var pendingTvApprovals: [String: String] = [:]
    /// Codes the daemon accepted whose rows are still on screen until the next list arrives.
    @Published private var answeredTvCodes = Set<String>()
    /// Level changes sent and not yet answered: request id to the device whose profile to re-read on a refusal.
    private var pendingTvLevels: [String: String] = [:]
    /// The re-reads asked for after a refusal: their answers leave the refusal on screen.
    private var tvRefusalRereads = Set<String>()

    enum RaiseOutcome: Equatable { case lapsed, contested, badProofs }

    /// A refusal, or a change the daemon made but could not save, in words next to its control.
    struct ActNotice: Equatable {
        var text: String
        /// The change holds only until the daemon restarts.
        var unsaved = false
        /// Offer "Try again": accept this key of this device once more.
        var retry: Retry?

        struct Retry: Equatable { let deviceId: String; let keyId: String }
    }

    enum ActivityLoad: Equatable { case notAsked, loaded, notAvailable, couldNotRead }

    /// What the "What this TV shows" section can say about one TV.
    enum TvProfileState: Equatable {
        case notConnected, notPrimary, loading
        case loaded(DeviceTvProfileWire)
    }

    /// What a request id sent for an acceptance verb, the focus switch or the activity query stands for.
    private enum ActRequest {
        case accept(deviceId: String, name: String, keyId: String)
        case stopAccepting(deviceId: String, name: String)
        case focus(tag: String, open: Bool)
        case activity
        /// Asked for on connect or when a window opens: a refusal says nothing a person asked for.
        case background
    }

    /// What the Devices window says about one phone's or iPad's Act.
    enum ActStatus: Equatable {
        case watch
        case pending(remaining: TimeInterval)
        /// "Stop <name> acting" was pressed on a raise that has not ended in a frame yet.
        case stopping
        case act(fingerprint: String?)
        case lapsed
        case contested
        case badProofs
    }

    /// How long a raise waits for the device (the daemon's own limit, 10 minutes).
    static let raiseWindow: TimeInterval = 10 * 60

    private weak var transport: DeviceAdminTransport?
    private let makeId: () -> String
    private let now: () -> Date
    /// When each device was first seen with an open raise (or when this Mac raised it).
    private var pendingSince: [String: Date] = [:]
    /// Why the primary just voided a raise (`act_contested`, `act_bad_proofs`); the `devices` frame that
    /// follows shows the device back on View.
    private var voidReason: RaiseOutcome?
    private var pendingPairRequest: String?
    private var cancelledPairRequests = Set<String>()
    private var pendingRevokes: [String: String] = [:]
    private var actRequests: [String: ActRequest] = [:]
    private var actRequestOrder: [String] = []
    /// Devices whose open raise was withdrawn here and whose next `devices` frame has not come yet.
    private var stoppingRaises = Set<String>()
    private static let actRequestLimit = 64

    init(transport: DeviceAdminTransport?, makeId: @escaping () -> String = { UUID().uuidString },
         now: @escaping () -> Date = Date.init) {
        self.transport = transport
        self.makeId = makeId
        self.now = now
    }

    // MARK: State

    var adminAvailability: Availability {
        if !connected { return .daemonNotRunning }
        if !devicesSupported || lastError == "server_unreachable" { return .serverUnreachable }
        switch level?.level {
        case nil: return lastError == "not_permitted_on_this_mac" ? .revokeOnly : .available
        case "full": return .available
        case "revoke_only": return .revokeOnly
        case "off": return .off
        // `read_only`, and any level this build does not know: never open a control for it.
        default: return .readOnly
        }
    }

    var pairFrom: [String] { level?.pairFrom ?? [] }

    var canPair: Bool { adminAvailability == .available }
    var canRevoke: Bool { adminAvailability == .available || adminAvailability == .revokeOnly }
    /// Raising Act needs this Mac's admin level to be `full`.
    var canRaise: Bool { adminAvailability == .available }
    /// Whether "Allow <device> to act" is offered for `device`: this Mac may raise, and the daemon's frame
    /// carried a `tier` for it (a daemon that predates Act sends none, and a raise there does nothing).
    /// An Apple TV is always View: no Act control is ever offered for one (the daemon refuses anyway).
    func canRaise(_ device: DeviceSummary) -> Bool { canRaise && device.advertisesTier && device.kind != "appletv" }
    /// Withdrawing Act is allowed from `revoke_only` up, like Revoke.
    var canWithdraw: Bool { canRevoke }
    /// New Code works only while the connection is up and this Mac may pair.
    var canRequestNewCode: Bool { canPair }

    var activeDevices: [DeviceSummary] { devices.filter { !$0.isRevoked } }
    var revokedDevices: [DeviceSummary] {
        devices.filter(\.isRevoked).sorted { ($0.revokedAt ?? .distantPast) > ($1.revokedAt ?? .distantPast) }
    }

    // MARK: Connection

    func connectionChanged(connected: Bool, devicesSupported: Bool, approvalsSupported: Bool = false,
                           decisionsSupported: Bool? = nil, perriSupported: Bool? = nil,
                           sessionsSupported: Bool? = nil) {
        self.connected = connected
        self.devicesSupported = connected && devicesSupported
        self.approvalsSupported = connected && approvalsSupported
        approvalsFromDevices = nil
        approvalsNotice = nil
        approvalsReadId = nil
        // Not told: ask the transport (`AppStore` does not pass it).
        self.decisionsSupported = connected && (decisionsSupported ?? transport?.supportsDeviceDecisions ?? false)
        decisionsFromDevices = nil
        decisionsNotice = nil
        decisionsReadId = nil
        self.perriSupported = connected && (perriSupported ?? transport?.supportsDevicePerri ?? false)
        perriFromDevices = nil
        perriNotice = nil
        perriReadId = nil
        self.sessionsSupported = connected && (sessionsSupported ?? transport?.supportsDeviceSessions ?? false)
        sessionsFromDevices = nil
        sessionsNotice = nil
        sessionsReadId = nil
        lastError = nil
        tvNotPrimary = false
        pendingRevokes.removeAll()
        if !connected {
            level = nil
            switch pair {
            case .issuing, .showing: pair = .connectionLost
            default: break
            }
            pendingPairRequest = nil
            forgetThisConnection()
        } else if self.devicesSupported {
            if self.approvalsSupported {
                let readId = makeId()
                approvalsReadId = readId
                transport?.deviceApprovalsGet(requestId: readId)
            }
            if self.decisionsSupported {
                let readId = makeId()
                decisionsReadId = readId
                transport?.deviceDecisionsGet(requestId: readId)
            }
            if self.perriSupported {
                let readId = makeId()
                perriReadId = readId
                transport?.devicePerriGet(requestId: readId)
            }
            if self.sessionsSupported {
                let readId = makeId()
                sessionsReadId = readId
                transport?.deviceSessionsGet(requestId: readId)
            }
            // The daemon sends the per-focus gates and who can send here only to a connection that asked.
            // (A connection is up only after its `welcome` set the operator nonce.)
            requestAcceptances()
            requestTvRequests()
        }
    }

    /// What a daemon told this connection is its own: a restarted daemon may say something else, and a
    /// stale "iPhone can send here" or an acceptance it no longer holds must not outlive it.
    private func forgetThisConnection() {
        presence = [:]
        closedFocuses = []
        gatesReceived = false
        acceptances = nil
        acceptNotices = [:]
        focusNotices = [:]
        acceptNotice = nil
        activityLoad = .notAsked
        uplinkSecurity = nil
        tvRequests = []
        tvProfiles = [:]
        tvNotice = nil
        tvProfileNotices = [:]
        pendingTvApprovals.removeAll()
        answeredTvCodes.removeAll()
        pendingTvLevels.removeAll()
        tvRefusalRereads.removeAll()
        actRequests.removeAll()
        actRequestOrder.removeAll()
    }

    // MARK: Pairing

    /// Ask for a code. `gesture` is the verdict of `HumanGesture.permit`; anything but a person's own
    /// input sends nothing.
    func beginPairing(gesture: HumanGestureVerdict) {
        let availability = adminAvailability
        guard availability == .available else {
            pair = .blocked
            probeIfStale(availability)
            return
        }
        guard case .human = gesture else {
            refuseGesture()
            return
        }
        gestureNotice = nil
        cancelOpenPairing()
        let id = makeId()
        pendingPairRequest = id
        pair = .issuing
        transport?.devicePairStart(requestId: id)
    }

    /// Cancel and forget the open pairing (the window closed, or Cancel). Leaves nothing open.
    func cancelPairing() {
        cancelOpenPairing()
        pair = .idle
    }

    private func cancelOpenPairing() {
        if case .showing(let info) = pair {
            transport?.devicePairCancel(requestId: makeId(), pairingId: info.pairingId)
        }
        if let pending = pendingPairRequest {
            cancelledPairRequests.insert(pending)
            pendingPairRequest = nil
        }
    }

    /// The Pair window came to the front. After a refusal or an unreachable answer, ask again: the answer
    /// tells whether the server is back (or still gone).
    func windowBecameKey() {
        probeIfStale(adminAvailability)
    }

    /// While the Pair window waits for the server, ask again (it calls this every few seconds). Nothing is
    /// asked once the window is closed (`idle`).
    func probeWhileWaiting() {
        guard lastError == "server_unreachable", pair != .idle else { return }
        requestList()
    }

    // MARK: Devices

    func requestList() {
        guard connected, devicesSupported else { return }
        transport?.deviceList(requestId: makeId())
    }

    func revoke(deviceId: String, gesture: HumanGestureVerdict) {
        guard case .human = gesture else {
            refuseGesture()
            return
        }
        guard canRevoke else { return }
        gestureNotice = nil
        let id = makeId()
        pendingRevokes[id] = deviceId
        revokeStatus[deviceId] = "Revoking\u{2026}"
        transport?.deviceRevoke(requestId: id, device: deviceId)
    }

    // MARK: Act

    /// Where `device`'s Act stands, for its row.
    func actStatus(of device: DeviceSummary) -> ActStatus {
        switch device.actTier {
        case .act: return .act(fingerprint: device.actKeyFingerprint)
        case .pending:
            if stoppingRaises.contains(device.id) { return .stopping }
            let since = pendingSince[device.id] ?? now()
            let left = Self.raiseWindow - now().timeIntervalSince(since)
            return left > 0 ? .pending(remaining: left) : .lapsed
        case .watch:
            switch raiseOutcome[device.id] {
            case .lapsed: return .lapsed
            case .contested: return .contested
            case .badProofs: return .badProofs
            case nil: return .watch
            }
        }
    }

    /// Step 1: ask the primary to raise `deviceId` to Act. Nothing changes for the device until it confirms.
    func raiseAct(deviceId: String, gesture: HumanGestureVerdict) {
        guard case .human = gesture else { return refuseGesture() }
        guard canRaise, let device = devices.first(where: { $0.id == deviceId }),
              !device.isRevoked, device.canHoldAct, device.actTier != .act else { return }
        gestureNotice = nil
        raiseOutcome[deviceId] = nil
        pendingSince[deviceId] = now()
        transport?.deviceSetTier(requestId: makeId(), device: deviceId, tier: "act")
    }

    /// Take Act away (or cancel an open raise). Allowed from `revoke_only` up.
    func withdrawAct(deviceId: String, gesture: HumanGestureVerdict) {
        guard case .human = gesture else { return refuseGesture() }
        guard canWithdraw else { return }
        gestureNotice = nil
        raiseOutcome[deviceId] = nil
        pendingSince[deviceId] = nil
        if devices.first(where: { $0.id == deviceId })?.actTier == .pending { stoppingRaises.insert(deviceId) }
        transport?.deviceSetTier(requestId: makeId(), device: deviceId, tier: "watch")
    }

    /// Ask this Mac's daemon for its acceptances. The daemon then also sends the per-focus gates and who can
    /// send where, and keeps sending them while this connection lasts. A refusal (a Mac that is not a
    /// satellite) is not shown: nobody pressed anything.
    func requestAcceptances() {
        guard connected else { return }
        let id = makeId()
        track(id, .background)
        transport?.deviceActAcceptancesGet(requestId: id)
    }

    /// Accept exactly the entry the human saw (device id and key id): a key that changed in between is
    /// refused by the daemon (`key_changed`). Sent only with the connection's operator nonce.
    func accept(deviceId: String, keyId: String, gesture: HumanGestureVerdict) {
        let name = acceptances?.pending.first { $0.deviceId == deviceId && $0.keyId == keyId }?.name
            ?? acceptances?.accepted.first { $0.deviceId == deviceId }?.name ?? deviceId
        sendAccept(deviceId: deviceId, keyId: keyId, accept: true, name: name, gesture: gesture)
    }

    /// Withdraw this Mac's acceptance of an accepted device.
    func stopAccepting(deviceId: String, gesture: HumanGestureVerdict) {
        guard let entry = acceptances?.accepted.first(where: { $0.deviceId == deviceId }) else { return }
        sendAccept(deviceId: deviceId, keyId: entry.keyId, accept: false, name: entry.name, gesture: gesture)
    }

    /// "Try again" after an Accept the daemon could not save.
    func retryAccept(_ retry: ActNotice.Retry, gesture: HumanGestureVerdict) {
        accept(deviceId: retry.deviceId, keyId: retry.keyId, gesture: gesture)
    }

    private func sendAccept(deviceId: String, keyId: String, accept: Bool, name: String, gesture: HumanGestureVerdict) {
        guard case .human = gesture else { return refuseGesture() }
        guard connected else { return }
        gestureNotice = nil
        acceptNotices[deviceId] = nil
        let id = makeId()
        track(id, accept ? .accept(deviceId: deviceId, name: name, keyId: keyId)
                         : .stopAccepting(deviceId: deviceId, name: name))
        let sent = transport?.deviceActAccept(requestId: id, deviceId: deviceId, keyId: keyId, accept: accept) ?? false
        acceptNotice = sent ? nil : DeviceAdminCopy.cantAcceptHere
        if !sent { actRequests[id] = nil }
    }

    private func track(_ id: String, _ request: ActRequest) {
        actRequests[id] = request
        actRequestOrder.append(id)
        while actRequestOrder.count > Self.actRequestLimit { actRequests[actRequestOrder.removeFirst()] = nil }
    }

    /// A pending device whose name is close to, but not the same as, another device's: a lookalike a person
    /// could mistake for the real one. Compared ignoring case, spaces and punctuation.
    func similarDeviceName(for entry: DeviceActEntryWire) -> String? {
        let mine = Self.normalized(entry.name)
        guard !mine.isEmpty else { return nil }
        let others = activeDevices.filter { $0.id != entry.deviceId }.map(\.name)
            + (acceptances?.accepted ?? []).filter { $0.deviceId != entry.deviceId }.map(\.name)
        return others.first { other in
            let theirs = Self.normalized(other)
            return !theirs.isEmpty && (mine == theirs || Self.editDistance(mine, theirs) <= 2)
        }
    }

    private static func normalized(_ name: String) -> String {
        String(name.lowercased().unicodeScalars.filter { CharacterSet.alphanumerics.contains($0) })
    }

    /// Levenshtein distance (inputs are short device names).
    private static func editDistance(_ a: String, _ b: String) -> Int {
        let a = Array(a), b = Array(b)
        var row = Array(0...b.count)
        for i in 0..<a.count {
            var prev = row[0]
            row[0] = i + 1
            for j in 0..<b.count {
                let above = row[j + 1]
                row[j + 1] = a[i] == b[j] ? prev : min(prev, above, row[j]) + 1
                prev = above
            }
        }
        return row[b.count]
    }

    // MARK: Device activity

    func requestActivity() {
        guard connected else { return }
        let id = makeId()
        track(id, .activity)
        if transport?.deviceActivityQuery(requestId: id) != true {
            actRequests[id] = nil
            activityLoad = devicesSupported ? .couldNotRead : .notAvailable
        }
    }

    /// The rows the table shows, each with an id that cannot collide with another row's (two refusal or
    /// status lines can share a time and carry no action id).
    struct ActivityRow: Identifiable, Equatable {
        let id: String
        let entry: DeviceActivityEntryWire
    }

    var visibleActivityRows: [ActivityRow] {
        var seen: [String: Int] = [:]
        return visibleActivity.map { entry in
            let n = seen[entry.id, default: 0]
            seen[entry.id] = n + 1
            return ActivityRow(id: "\(entry.id)#\(n)", entry: entry)
        }
    }

    /// The log as the table shows it: newest first, narrowed to `activityFilter`.
    var visibleActivity: [DeviceActivityEntryWire] {
        activity.filter { activityFilter == nil || $0.deviceId == activityFilter }
    }

    struct ActivityDevice: Identifiable, Equatable {
        let id: String
        let name: String
    }

    /// The devices that appear in the log, by name, for the filter.
    var activityDevices: [ActivityDevice] {
        var seen = Set<String>(), out: [ActivityDevice] = []
        for e in activity where seen.insert(e.deviceId).inserted { out.append(ActivityDevice(id: e.deviceId, name: e.deviceName)) }
        return out.sorted { $0.name.localizedCaseInsensitiveCompare($1.name) == .orderedAscending }
    }

    // MARK: Per focus

    func isFocusOpenToDevices(_ tag: String) -> Bool { !closedFocuses.contains(tag) }

    /// The device names on `tag` ("iPhone can send here"), or nil.
    /// Nil while the focus is switched off for devices: they cannot send there, whoever is attached.
    func presenceLabel(for tag: String) -> String? {
        guard isFocusOpenToDevices(tag), let names = presence[tag], !names.isEmpty else { return nil }
        return DeviceAdminCopy.canSendHere(names)
    }

    /// The plain line above a focus's composer: what the daemon said about its switch (refused, or not
    /// saved), then who can send there. Nil when there is nothing to say.
    func deviceLine(for tag: String) -> String? {
        let parts = [focusNotices[tag]?.text, presenceLabel(for: tag)].compactMap { $0 }
        return parts.isEmpty ? nil : parts.joined(separator: " \u{00B7} ")
    }

    /// Switch device messages on or off for one focus. Switching them **on** is the permissive direction and
    /// needs a human gesture; switching them off never does. Sent only with the operator nonce.
    func setFocusSend(tag: String, open: Bool, gesture: HumanGestureVerdict) {
        if open, case .refused = gesture { return refuseGesture() }
        guard connected, gatesReceived else { return }
        focusNotices[tag] = nil
        let id = makeId()
        track(id, .focus(tag: tag, open: open))
        if transport?.focusDeviceSendSet(requestId: id, tag: tag, open: open) != true {
            actRequests[id] = nil
            focusNotices[tag] = ActNotice(text: DeviceAdminCopy.cantAcceptHere)
        }
    }

    /// Whether the per-focus switch is offered: only once this connection's daemon has sent its gates.
    var canSwitchFocusSend: Bool { connected && gatesReceived }

    // MARK: Approvals from devices

    var canSwitchApprovals: Bool { connected && approvalsSupported }

    /// Why the switch is disabled, nil when it is not.
    var approvalsSwitchNote: String? {
        if !connected { return DeviceAdminCopy.approvalsNotConnected }
        return approvalsSupported ? nil : DeviceAdminCopy.approvalsNeedsDaemon
    }

    /// Let accepted devices answer held requests, or stop. Turning it **on** is the permissive direction and
    /// needs a person's gesture; turning it off never does. The switch follows the daemon's next state frame.
    func setApprovalsFromDevices(_ on: Bool, gesture: HumanGestureVerdict) {
        if on, case .refused = gesture {
            approvalsNotice = DeviceAdminCopy.approvalsNeedsClick
            return
        }
        guard canSwitchApprovals else { return }
        approvalsNotice = nil
        if transport?.deviceApprovalsSet(requestId: makeId(), enabled: on) != true {
            approvalsNotice = DeviceAdminCopy.approvalsCantSend
        }
    }

    private func handleApprovalsState(_ w: DeviceApprovalsStateWire) {
        // Absent `enabled` (a refusal) says nothing about the switch: keep what is known.
        if let enabled = w.enabled { approvalsFromDevices = enabled }
        if w.enabled == nil, w.error != nil, let id = w.requestId, id == approvalsReadId {
            approvalsNotice = DeviceAdminCopy.approvalsCantRead
            return
        }
        switch w.error {
        case nil: approvalsNotice = nil
        case "save_failed"?: approvalsNotice = "Not saved: the config file could not be written"
        case "not_operator_app"?: approvalsNotice = "Not saved: Nostromo isn't verified as the operator"
        case .some: approvalsNotice = "Not saved"
        }
    }

    // MARK: Decisions from devices

    var canSwitchDecisions: Bool { connected && decisionsSupported }

    /// Why the switch is disabled, nil when it is not.
    var decisionsSwitchNote: String? {
        if !connected { return DeviceAdminCopy.approvalsNotConnected }
        return decisionsSupported ? nil : DeviceAdminCopy.approvalsNeedsDaemon
    }

    /// Let accepted devices answer decisions, or stop. As for approvals: **on** needs a person's gesture, off
    /// never does, and the switch follows the daemon's next state frame.
    func setDecisionsFromDevices(_ on: Bool, gesture: HumanGestureVerdict) {
        if on, case .refused = gesture {
            decisionsNotice = DeviceAdminCopy.approvalsNeedsClick
            return
        }
        guard canSwitchDecisions else { return }
        decisionsNotice = nil
        if transport?.deviceDecisionsSet(requestId: makeId(), enabled: on) != true {
            decisionsNotice = DeviceAdminCopy.approvalsCantSend
        }
    }

    private func handleDecisionsState(_ w: DeviceApprovalsStateWire) {
        if let enabled = w.enabled { decisionsFromDevices = enabled }
        if w.enabled == nil, w.error != nil, let id = w.requestId, id == decisionsReadId {
            decisionsNotice = DeviceAdminCopy.approvalsCantRead
            return
        }
        switch w.error {
        case nil: decisionsNotice = nil
        case "save_failed"?: decisionsNotice = "Not saved: the config file could not be written"
        case "not_operator_app"?: decisionsNotice = "Not saved: Nostromo isn't verified as the operator"
        case .some: decisionsNotice = "Not saved"
        }
    }

    // MARK: Perri from devices

    var canSwitchPerri: Bool { connected && perriSupported }

    /// Why the switch is disabled, nil when it is not.
    var perriSwitchNote: String? {
        if !connected { return DeviceAdminCopy.approvalsNotConnected }
        return perriSupported ? nil : DeviceAdminCopy.approvalsNeedsDaemon
    }

    /// Let accepted devices start Perri's review and answer her decisions, or stop. **On** needs a person's
    /// gesture, off never does, and the switch follows the daemon's next state frame.
    func setPerriFromDevices(_ on: Bool, gesture: HumanGestureVerdict) {
        if on, case .refused = gesture {
            perriNotice = DeviceAdminCopy.approvalsNeedsClick
            return
        }
        guard canSwitchPerri else { return }
        perriNotice = nil
        if transport?.devicePerriSet(requestId: makeId(), enabled: on) != true {
            perriNotice = DeviceAdminCopy.approvalsCantSend
        }
    }

    private func handlePerriState(_ w: DeviceApprovalsStateWire) {
        if let enabled = w.enabled { perriFromDevices = enabled }
        if w.enabled == nil, w.error != nil, let id = w.requestId, id == perriReadId {
            perriNotice = DeviceAdminCopy.approvalsCantRead
            return
        }
        switch w.error {
        case nil: perriNotice = nil
        case "save_failed"?: perriNotice = "Not saved: the config file could not be written"
        case "not_operator_app"?: perriNotice = "Not saved: Nostromo isn't verified as the operator"
        case .some: perriNotice = "Not saved"
        }
    }

    // MARK: New sessions from devices

    var canSwitchSessions: Bool { connected && sessionsSupported }

    /// Why the switch cannot be used, nil when it can.
    var sessionsSwitchNote: String? {
        if !connected { return DeviceAdminCopy.approvalsNotConnected }
        return sessionsSupported ? nil : DeviceAdminCopy.approvalsNeedsDaemon
    }

    /// Let accepted devices start a session on this Mac, or stop. **On** needs a person's gesture, off never
    /// does, and the switch follows the daemon's next state frame.
    func setSessionsFromDevices(_ on: Bool, gesture: HumanGestureVerdict) {
        if on, case .refused = gesture {
            sessionsNotice = DeviceAdminCopy.approvalsNeedsClick
            return
        }
        guard canSwitchSessions else { return }
        sessionsNotice = nil
        if transport?.deviceSessionsSet(requestId: makeId(), enabled: on) != true {
            sessionsNotice = DeviceAdminCopy.approvalsCantSend
        }
    }

    private func handleSessionsState(_ w: DeviceApprovalsStateWire) {
        if let enabled = w.enabled { sessionsFromDevices = enabled }
        if w.enabled == nil, w.error != nil, let id = w.requestId, id == sessionsReadId {
            sessionsNotice = DeviceAdminCopy.approvalsCantRead
            return
        }
        switch w.error {
        case nil: sessionsNotice = nil
        case "save_failed"?: sessionsNotice = "Not saved: the config file could not be written"
        case "not_operator_app"?: sessionsNotice = "Not saved: Nostromo isn't verified as the operator"
        case .some: sessionsNotice = "Not saved"
        }
    }

    // MARK: Frames

    func handle(_ msg: ServerMsg) {
        switch msg {
        case .devicePairing(let w): handlePairing(w)
        case .devicePairOutcome(let w): handleOutcome(w)
        case .devices(let w):
            trackRaises(to: w.devices)
            devices = w.devices
            hasList = true
            if lastError == "server_unreachable" { lastError = nil }
            settleBlockedPair()
        case .deviceRevoked(let w):
            guard pendingRevokes.removeValue(forKey: w.requestId) != nil else { return }
            revokeStatus[w.deviceId] = w.wasConnected ? DeviceAdminCopy.wasConnected : DeviceAdminCopy.wasNotConnected
        case .deviceAdminError(let w): handleError(w)
        case .deviceTvRequests(let w):
            tvRequests = w.requests
            answeredTvCodes.removeAll()
        case .deviceTvRequestsChanged: requestTvRequests()
        case .deviceTvApproveResp(let w): handleTvApprove(w)
        case .deviceTvProfile(let w):
            tvProfiles[w.device] = w
            pendingTvLevels[w.requestId] = nil
            if tvRefusalRereads.remove(w.requestId) == nil { tvProfileNotices[w.device] = nil }
        case .deviceActAcceptances(let w):
            acceptances = w
            if let id = w.requestId, let request = actRequests.removeValue(forKey: id) {
                switch request {
                case .accept(let deviceId, _, _), .stopAccepting(let deviceId, _): acceptNotices[deviceId] = nil
                case .focus, .activity, .background: break
                }
            }
        case .deviceActivity(let w):
            actRequests[w.requestId] = nil
            activity = w.entries.sorted { $0.ts > $1.ts }
            activityLoad = .loaded
        case .focusDevicePresence(let w):
            if w.devices.isEmpty { presence[w.tag] = nil } else { presence[w.tag] = w.devices }
        case .focusDeviceGates(let w):
            closedFocuses = Set(w.closed)
            gatesReceived = true
        case .deviceApprovalsState(let w):
            if w.forSessions {
                handleSessionsState(w)
            } else if w.forPerri {
                handlePerriState(w)
            } else if w.forDecisions {
                handleDecisionsState(w)
            } else {
                handleApprovalsState(w)
            }
        case .uplinkSecurityState(let w):
            uplinkSecurity = w
        case .deviceAdminLevel(let w):
            level = w
            if lastError == "not_permitted_on_this_mac" || lastError == "server_unreachable" { lastError = nil }
            settleBlockedPair()
        default: break
        }
    }

    private func handlePairing(_ w: DevicePairingWire) {
        if cancelledPairRequests.remove(w.requestId) != nil {
            // The window closed before the code arrived: it must not stay open on the primary.
            transport?.devicePairCancel(requestId: makeId(), pairingId: w.pairingId)
            return
        }
        guard w.requestId == pendingPairRequest, case .issuing = pair else { return }
        pendingPairRequest = nil
        pair = .showing(DevicePairingInfo(pairingId: w.pairingId, code: w.code, serverUrl: w.serverUrl,
                                          expiresAt: w.expiresAt, serverFingerprint: w.serverFingerprint))
    }

    private func handleOutcome(_ w: DevicePairOutcomeWire) {
        guard case .showing(let info) = pair, info.pairingId == w.pairingId else { return }
        switch w.outcome {
        case .paired: pair = .paired(name: w.name ?? "")
        case .expired: pair = .expired
        case .cancelled: pair = .idle
        case .lockedOut: pair = .lockedOut
        case .connectionLost:
            // On a satellite the local socket stays up while the uplink to the primary is gone: nothing can be
            // asked of the server until an answer comes back (D3).
            pair = .connectionLost
            lastError = "server_unreachable"
            requestList()
        case .failed: pair = .failed
        case .secured: pair = .secured(name: w.name ?? "")
        case .unknown: pair = .issueFailed
        }
    }

    private func handleError(_ w: DeviceAdminErrorWire) {
        if w.reason == "tv_on_primary" || w.reason == "tv_levels_on_primary" {
            // A satellite: Apple TVs are approved, and their levels set, on the primary.
            tvNotPrimary = true
            tvRequests = []
            tvNotice = nil
            pendingTvApprovals[w.requestId] = nil
            pendingTvLevels[w.requestId] = nil
            return
        }
        if pendingTvApprovals.removeValue(forKey: w.requestId) != nil {
            tvNotice = DeviceAdminCopy.tvFailed
            return
        }
        if let deviceId = pendingTvLevels.removeValue(forKey: w.requestId) {
            tvProfileNotices[deviceId] = w.reason == "not_saved"
                ? DeviceAdminCopy.tvLevelNotSaved : DeviceAdminCopy.tvLevelNotChanged
            if let reread = requestTvProfile(deviceId: deviceId) { tvRefusalRereads.insert(reread) }
            return
        }
        switch w.reason {
        case "act_contested": voidReason = .contested; return
        case "act_bad_proofs": voidReason = .badProofs; return
        default: break
        }
        if let request = actRequests.removeValue(forKey: w.requestId) {
            handleActError(request, reason: w.reason)
            return
        }
        if w.requestId == pendingPairRequest {
            pendingPairRequest = nil
            switch w.reason {
            case "server_unreachable", "not_permitted_on_this_mac":
                lastError = w.reason
                pair = .blocked
            default:
                // `too_many_pairings`, `devices_unavailable`, or a reason this build does not know.
                pair = .issueFailed
            }
            return
        }
        cancelledPairRequests.remove(w.requestId)
        if let deviceId = pendingRevokes.removeValue(forKey: w.requestId) {
            switch w.reason {
            case "server_unreachable":
                lastError = w.reason
                revokeStatus[deviceId] = nil
            case "not_permitted_on_this_mac":
                revokeStatus[deviceId] = DeviceAdminCopy.readOnly
            case "unknown_device":
                revokeStatus[deviceId] = "This device is already gone."
            default:
                revokeStatus[deviceId] = "Couldn't revoke this device. Try again."
            }
            return
        }
        if w.reason == "server_unreachable" || w.reason == "connection_lost" { lastError = "server_unreachable" }
    }

    /// A refusal of an acceptance verb, the focus switch or the activity query: said next to its control.
    /// `not_saved` is not a refusal: the daemon changed its own answer and could not write it down, so the
    /// change holds only until it restarts. It is never shown as settled.
    private func handleActError(_ request: ActRequest, reason: String) {
        switch request {
        case .background:
            return
        case .accept(let deviceId, let name, let keyId):
            if reason == "not_saved" {
                acceptNotices[deviceId] = ActNotice(text: DeviceAdminCopy.acceptNotSaved(name: name, accepting: true),
                                                    unsaved: true,
                                                    retry: ActNotice.Retry(deviceId: deviceId, keyId: keyId))
            } else {
                acceptNotices[deviceId] = ActNotice(text: DeviceAdminCopy.acceptRefused(reason, name: name))
                // A changed key means the row on screen is stale: ask for the current one.
                if reason == "key_changed" || reason == "not_in_roster" { requestAcceptances() }
            }
        case .stopAccepting(let deviceId, let name):
            if reason == "not_saved" {
                acceptNotices[deviceId] = ActNotice(text: DeviceAdminCopy.acceptNotSaved(name: name, accepting: false),
                                                    unsaved: true)
            } else {
                acceptNotices[deviceId] = ActNotice(text: DeviceAdminCopy.acceptRefused(reason, name: name))
            }
        case .focus(let tag, let open):
            focusNotices[tag] = reason == "not_saved"
                ? ActNotice(text: DeviceAdminCopy.focusNotSaved(open: open), unsaved: true)
                : ActNotice(text: DeviceAdminCopy.focusSwitchRefused(reason))
        case .activity:
            activityLoad = reason == "not_available" ? .notAvailable : .couldNotRead
        }
    }

    /// A raise that ended without Act: after the window it lapsed; or the primary said it voided it
    /// (a second device answered, or three bad confirmations). A withdraw by this Mac forgets the raise
    /// first, so it shows neither.
    private func trackRaises(to new: [DeviceSummary]) {
        for device in new where device.actTier != .pending { stoppingRaises.remove(device.id) }
        for device in new {
            switch device.actTier {
            case .pending:
                if pendingSince[device.id] == nil { pendingSince[device.id] = now() }
                raiseOutcome[device.id] = nil
            case .act:
                pendingSince[device.id] = nil
                raiseOutcome[device.id] = nil
            case .watch:
                guard let since = pendingSince.removeValue(forKey: device.id) else { continue }
                if let voided = voidReason {
                    raiseOutcome[device.id] = voided
                } else if now().timeIntervalSince(since) >= Self.raiseWindow {
                    raiseOutcome[device.id] = .lapsed
                }
            }
        }
        voidReason = nil
    }

    // MARK: Apple TV

    /// The server key to compare with the TV's screen: only the key this Mac has pinned. A key that a pairing
    /// code once carried may be out of date, so it is never offered here. Nil when there is no pin.
    var serverFingerprint: String? {
        guard let state = uplinkSecurity, state.uplinkSecurity == .pinned else { return nil }
        return state.serverFingerprint
    }

    func requestTvRequests() {
        guard connected, devicesSupported else { return }
        transport?.deviceTvRequests(requestId: makeId())
    }

    /// Returns the request id, nil when nothing was sent.
    @discardableResult
    func requestTvProfile(deviceId: String) -> String? {
        guard connected, devicesSupported else { return nil }
        let id = makeId()
        transport?.deviceTvProfile(requestId: id, device: deviceId)
        return id
    }

    func tvProfileState(deviceId: String) -> TvProfileState {
        if tvNotPrimary { return .notPrimary }
        if let profile = tvProfiles[deviceId] { return .loaded(profile) }
        switch adminAvailability {
        case .serverUnreachable, .daemonNotRunning: return .notConnected
        case .available, .revokeOnly, .readOnly, .off: return .loading
        }
    }

    /// Whether an approval or denial of `code` is on its way, or was accepted and its row has not gone yet.
    /// A second press then would only be refused, under a successful answer.
    func isTvDecisionPending(code: String) -> Bool {
        answeredTvCodes.contains(code) || pendingTvApprovals.values.contains(code)
    }

    /// Approve the Apple TV whose screen shows `code`. Nothing is sent unless a person pressed the button
    /// and the code is six digits.
    func approveTv(code: String, gesture: HumanGestureVerdict) {
        sendTvDecision(code: code, gesture: gesture) { id, code in transport?.deviceTvApprove(requestId: id, code: code) }
    }

    func denyTv(code: String, gesture: HumanGestureVerdict) {
        sendTvDecision(code: code, gesture: gesture) { id, code in transport?.deviceTvDeny(requestId: id, code: code) }
    }

    /// Set what an Apple TV shows for a host (`tag` nil) or one focus. `level` nil restores the host default
    /// or clears the focus override.
    func setTvLevel(deviceId: String, host: String, tag: String?, level: String?, gesture: HumanGestureVerdict) {
        guard case .human = gesture else {
            refuseGesture()
            return
        }
        guard canPair else { return }
        gestureNotice = nil
        let id = makeId()
        pendingTvLevels[id] = deviceId
        transport?.deviceTvSetLevel(requestId: id, device: deviceId, host: host, tag: tag, level: level)
    }

    private func sendTvDecision(code: String, gesture: HumanGestureVerdict, send: (String, String) -> Void) {
        guard case .human = gesture else {
            refuseGesture()
            return
        }
        guard canPair else { return }
        gestureNotice = nil
        guard code.count == 6, code.allSatisfy({ $0.isASCII && $0.isNumber }) else {
            tvNotice = DeviceAdminCopy.tvWrongCode
            return
        }
        guard !isTvDecisionPending(code: code) else { return }
        let id = makeId()
        pendingTvApprovals[id] = code
        send(id, code)
    }

    private func handleTvApprove(_ w: DeviceTvApproveRespWire) {
        guard let code = pendingTvApprovals.removeValue(forKey: w.requestId) else { return }
        if w.ok {
            answeredTvCodes.insert(code)
            tvNotice = nil
            requestTvRequests()
            requestList()
            return
        }
        switch w.error {
        case "wrong_code"?: tvNotice = DeviceAdminCopy.tvWrongCode
        case "not_found"?, "expired"?:
            tvNotice = DeviceAdminCopy.tvGone
            requestTvRequests()
        case "save_failed"?: tvNotice = DeviceAdminCopy.tvSaveFailed
        default: tvNotice = DeviceAdminCopy.tvFailed
        }
    }

    // MARK: Private

    /// Say so when a press was not a person's own input, instead of doing nothing silently.
    private func refuseGesture() {
        gestureNotice = DeviceAdminCopy.notAUserAction
        ActivationAudit.note("devices:gesture-refused")
    }

    /// Below `full` (or after an error) the app cannot tell a Mac that may not pair from a satellite whose
    /// uplink dropped (the satellite forgets its level and tells no local client). A `DeviceList` is allowed
    /// at revoke-only and read-only, and the answer says which it is: `server_unreachable` or the list.
    private func probeIfStale(_ availability: Availability) {
        switch availability {
        case .revokeOnly, .readOnly, .serverUnreachable: requestList()
        case .available, .off, .daemonNotRunning: break
        }
    }

    /// A blocked window whose block lifted (the server answered) goes back to asking for a code.
    private func settleBlockedPair() {
        if pair == .blocked, adminAvailability == .available { pair = .idle }
    }
}
