import Foundation

/// Every word the who-can-connect chip, its popover, the confirmations and Settings ▸ Devices say, as a
/// function of the wire. Pure: no AppKit, no clock of its own (the caller passes `now`), so each sentence is
/// pinned by `AccessCopyTests`. Nothing here ever shows free text from a peer: a code decides.
enum AccessCopy {

    // MARK: Chip

    static let accessibilityLabel = "Device access"
    static let macOnlyGlyph = "lock.laptopcomputer"
    static let devicesGlyph = "ipad.and.iphone"

    static func glyph(_ access: SharingAccess) -> String {
        access == .macOnly ? macOnlyGlyph : devicesGlyph
    }

    static func chipText(_ access: SharingAccess) -> String {
        switch access {
        case .macOnly: return "Mac only"
        case .read:    return "Devices: read"
        case .send:    return "Devices: send"
        }
    }

    /// The widest chip text: the slot is this wide so a state change never changes the composer.
    static let allChipTexts = [SharingAccess.macOnly, .read, .send].map(chipText)

    static func accessibilityValue(_ access: SharingAccess) -> String {
        switch access {
        case .macOnly: return "Kept on this Mac"
        case .read:    return "Your devices can read"
        case .send:    return "Your devices can read and send"
        }
    }

    static func accessibilityHint(action: SharingOffer) -> String {
        action == .none ? "Shows why" : "Shows why and lets you change it"
    }

    static let sidebarLockDescription = "Kept on this Mac"

    // MARK: Popover

    static func headline(_ access: SharingAccess) -> String {
        switch access {
        case .macOnly: return "Kept on this Mac"
        case .read:    return "Your devices can read this session"
        case .send:    return "Your devices can read and send here"
        }
    }

    /// "today 9:14", "yesterday 16:02", else "Dec 3, 9:14", in the Mac's calendar.
    static func timeText(_ date: Date, now: Date, calendar: Calendar = .current) -> String {
        let clock = DateFormatter()
        clock.locale = Locale(identifier: "en_US_POSIX")
        clock.calendar = calendar
        clock.timeZone = calendar.timeZone
        clock.dateFormat = "H:mm"
        let time = clock.string(from: date)
        if calendar.isDate(date, inSameDayAs: now) { return "today \(time)" }
        if let yesterday = calendar.date(byAdding: .day, value: -1, to: now), calendar.isDate(date, inSameDayAs: yesterday) {
            return "yesterday \(time)"
        }
        clock.dateFormat = "MMM d, H:mm"
        return clock.string(from: date)
    }

    /// `base` and its time as one sentence: "Kept on this Mac by you, today 9:14." (no time: no clause).
    private static func sentence(_ base: String, at date: Date?, now: Date, calendar: Calendar) -> String {
        guard let date else { return base + "." }
        return "\(base), \(timeText(date, now: now, calendar: calendar))."
    }

    private static func remoteShellBase(env: String?, capital: Bool) -> String {
        let lead = capital ? "Followed" : "followed"
        guard let env, !env.isEmpty else { return "\(lead) a remote shell" }
        return "\(lead) a remote shell (\(env))"
    }

    /// The lines one blocker adds (one, or two for a protected repository).
    static func blockerLines(_ b: SharingBlockerWire, now: Date, calendar: Calendar = .current) -> [String] {
        func s(_ base: String) -> String { sentence(base, at: b.at, now: now, calendar: calendar) }
        switch b.code {
        case .remoteShell:          return [s(remoteShellBase(env: b.env, capital: true))]
        case .remoteShellFollowing: return ["Following a remote shell now."]
        case .propagated:           return [s("Got text from a session that is kept on this Mac")]
        case .workItem:             return ["Started from a Teri work item."]
        case .seeded:               return ["Started with context from another session."]
        case .resumedSensitive:     return ["Resumed from a conversation that was kept on this Mac."]
        case .recordRecovery:       return ["Marked while Nostromo was recovering lost records."]
        case .noReasonRecorded:     return ["Marked before Nostromo recorded reasons."]
        case .keptByYou:            return [s("Kept on this Mac by you")]
        case .protectedRepo:
            let repo = (b.repo?.isEmpty == false) ? b.repo! : "This repository"
            return ["\(repo) is a protected repository on this Mac.",
                    "To share it, add it to phi_repos_exempt in this Mac's config and restart."]
        case .hostNotSharing:       return ["This Mac doesn't share transcripts (share_transcripts is off)."]
        case .workEgress:           return ["This Mac sends only metadata to Tokyo, so devices can't open its sessions."]
        case .sensitiveListUnreadable:
            return ["Nostromo can't read its list of sensitive sessions, so everything is kept on this Mac."]
        case .sharingChoicesUnreadable:
            return ["Nostromo can't read its list of sharing choices, so everything is kept on this Mac."]
        case .unknown:              return ["Kept on this Mac for a reason this version can't show."]
        }
    }

    /// The mark's phrase in lower case, for "Marked: <phrase>, <time>."
    static func markPhrase(_ m: SharingMarkWire) -> String {
        switch m.code {
        case .remoteShell:       return remoteShellBase(env: m.env, capital: false)
        case .propagated:        return "got text from a session that is kept on this Mac"
        case .workItem:          return "started from a Teri work item"
        case .seeded:            return "started with context from another session"
        case .restricted:        return "a restricted session"
        case .builtInAgent:      return "a built-in assistant"
        case .resumedSensitive:  return "resumed from a conversation that was kept on this Mac"
        case .recordRecovery:    return "while Nostromo was recovering lost records"
        case .noReasonRecorded:  return "before Nostromo recorded reasons"
        case .unknown:           return "for a reason this version can't show"
        }
    }

    static func markLine(_ m: SharingMarkWire, now: Date, calendar: Calendar = .current) -> String {
        sentence("Marked: \(markPhrase(m))", at: m.at, now: now, calendar: calendar)
    }

    static func sendLine(_ b: SharingSendBlocker) -> String {
        switch b {
        case .focusSwitchOff:
            return "Devices can't send here: messages from devices are switched off for this focus."
        case .noDeviceAccepted:
            return "No device is accepted on this Mac (Nostromo \u{25B8} Devices\u{2026})."
        case .unknown:
            return "Devices can't send here for a reason this version can't show."
        }
    }

    /// "iPhone is open here." / "iPhone and iPad are open here." Nil for nobody.
    static func presenceLine(_ names: [String]) -> String? {
        switch names.count {
        case 0: return nil
        case 1: return "\(names[0]) is open here."
        default: return names.dropLast().joined(separator: ", ") + " and \(names[names.count - 1]) are open here."
        }
    }

    static let notSavedLine = "The last change was not saved. What is shown is what Nostromo is doing now."
    static let uplinkLine = "Devices can't reach this Mac right now: not connected to Tokyo."

    /// The popover's lines, in order: headline, a line per blocker, what is shared and marked, the send
    /// lines, who is here, the uplink. (The action button and any result line follow, drawn by the popover.)
    static func popoverLines(_ session: SessionSharingWire, presence names: [String], uplinkConnected: Bool,
                             health: SharingHealth = .ok, now: Date, calendar: Calendar = .current) -> [String] {
        var lines = [headline(session.access)]
        for blocker in session.blockers { lines += blockerLines(blocker, now: now, calendar: calendar) }
        let open = session.access != .macOnly
        if open {
            switch session.shared {
            case .byDefault:
                lines.append("Shared by default.")
                lines += session.marks.map { markLine($0, now: now, calendar: calendar) }
            case .byYou:
                lines.append(sentence("Shared with your devices by you", at: session.sharedAt, now: now, calendar: calendar))
            case .none:
                break
            }
        }
        if open {
            lines += session.sendBlockers.map(sendLine)
            if let present = presenceLine(names) { lines.append(present) }
        }
        if !uplinkConnected { lines.append(uplinkLine) }
        if health == .notSaved { lines.append(notSavedLine) }
        return lines
    }

    // MARK: Share confirmation

    static let shareButton = "Share with My Devices\u{2026}"
    static let keepButton = "Keep on This Mac"
    static let confirmShareTitle = "Share this session with your devices?"
    static let confirmShareBody = "Your iPhone and iPad will be able to open it, including its recent history (up to the last 20 turns)."
    static let productionShellBold = "It contains output from a production shell."
    static let productionShellRest = "Secrets, SSNs and dates of birth are masked; names and record numbers are not."
    static let cancel = "Cancel"
    static let share = "Share"

    // MARK: Results

    enum RequestKind: Equatable { case keep, share, setting }

    static func resultLine(code: String, kind: RequestKind, health: SharingHealth = .ok) -> String {
        switch code {
        case "not_overridable": return "This session can't be shared from here."
        case "gesture_required": return "Click Share yourself to share this session."
        case "not_saved":
            switch kind {
            case .keep:    return "Kept on this Mac until Nostromo restarts: couldn't save."
            case .share:   return "Couldn't save, so this session was not shared."
            case .setting: return "Couldn't save, so the setting did not change."
            }
        case "sharing_unavailable": return healthLine(health) ?? "Sharing isn't available right now."
        default: return "Couldn't change this: \(code)."
        }
    }

    /// The line for a health that is not ok.
    static func healthLine(_ health: SharingHealth) -> String? {
        switch health {
        case .ok: return nil
        case .sensitiveListUnreadable:
            return "Nostromo can't read its list of sensitive sessions, so everything is kept on this Mac."
        case .sharingChoicesUnreadable:
            return "Nostromo can't read its list of sharing choices, so everything is kept on this Mac."
        case .notSaved: return "Nostromo couldn't save its sharing choices, so they hold only until it restarts."
        case .unknown: return "Sharing isn't available right now."
        }
    }

    // MARK: Settings

    static let settingTitle = "Share sessions with my devices"
    static let settingExplanation = "Your iPhone and iPad can open sessions on this Mac, including ones marked sensitive. Sessions that showed remote-shell output, built-in assistants, protected repositories and sessions you keep on this Mac stay here."
    static let subSettingTitle = "Also share sessions that have shown remote-shell output"
    static let unreasonedLine = "Older marks with no recorded reason are also shared (set in this Mac's config)."
    static let confirmSettingTitle = "Share sessions with your devices?"
    /// What turning the setting on does to a session marked for one reason (`docs/device-sharing.md`, "What
    /// each reason does"). Exhaustive on purpose: a new mark code does not compile until someone decides, and
    /// `AccessCopyTests` checks the confirmation's words against this table.
    enum SettingEffect: Equatable {
        /// The setting opens it (unless a held reason sits beside it).
        case opens
        /// It stays on this Mac.
        case held
    }

    static func settingEffect(_ code: SharingMarkCode) -> SettingEffect {
        switch code {
        case .workItem, .seeded, .propagated, .resumedSensitive: return .opens
        case .remoteShell, .recordRecovery, .noReasonRecorded, .restricted, .builtInAgent, .unknown: return .held
        }
    }

    static let confirmSettingBody = "This opens sessions that are marked only for a Teri work item, for seeded context, or because they were resumed from or got text from a session with such a reason. It does not open sessions that showed remote-shell output, sessions with no recorded reason (including after a lost record), sessions in protected repositories, the built-in focuses, or sessions you chose to keep on this Mac."
    /// Shown instead when the daemon says the remote-shell option is on while the setting is off (an old
    /// config, a hand edit). Turn On switches that option off; it is turned on again only by its own checkbox.
    static let confirmSettingBodyWithShell = confirmSettingBody.replacingOccurrences(
        of: "It does not open sessions that showed remote-shell output, ",
        with: "Sessions that showed output from a production shell are set to be shared too (an old setting): Turn On switches that off, and the checkbox below turns it back on. It does not open ")
    static let turnOn = "Turn On"
    static let confirmSubTitle = "Also share sessions with production shell output?"
    static let confirmSubBody = "Production shell output may be in those sessions, including their recent history (up to the last 20 turns). Secrets, SSNs and dates of birth are masked; names and record numbers are not."
    static let shareThem = "Share Them"

    static let needsNewerDaemon = "Needs a newer Nostromo daemon"
    static let daemonNotConnected = "Daemon not connected"
    static let workEgressLine = "This Mac sends only metadata to Tokyo, so devices can't open its sessions."
    static let noPrimaryLine = "This Mac isn't connected to a primary."

    /// Why the Devices section's checkboxes are disabled, nil when they are usable.
    static func settingsDisabledReason(featurePresent: Bool, connected: Bool, state: DeviceSharingStateWire?) -> String? {
        guard featurePresent else { return needsNewerDaemon }
        guard connected else { return daemonNotConnected }
        guard let state else { return daemonNotConnected }
        switch state.available {
        case .workEgress: return workEgressLine
        case .noUplink:   return noPrimaryLine
        case .unknown:    return healthLine(.unknown)
        case .yes:        break
        }
        return healthLine(state.health)
    }
}
