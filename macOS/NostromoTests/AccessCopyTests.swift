import XCTest

// Every word the who-can-connect chip, its popover, its confirmations and Settings > Devices say, as a
// function of the wire (`AccessCopy`). Pure: a fixed calendar (UTC) and clock (2026-12-04 12:00), so each
// sentence is pinned exactly.
//
// Mutations (to be run by hand), and the tests that fail for each:
//   A1 change any blocker sentence                              -> testEveryBlockerCodeSaysItsOwnSentence
//   A2 change any mark phrase, or drop "Marked: "               -> testEveryMarkCodeHasItsPhraseAndTheMarkedSentence
//   A3 popoverLines shows only the first blocker                -> testThePopoverListsEveryBlockerNotOnlyTheFirst
//   A4 shared/marks/send lines shown while kept on this Mac      -> testAKeptSessionShowsNeitherSharedNorMarksNorSendLinesNorPresence
//   A5 reorder headline/blockers/shared/send/presence/uplink     -> testAnOpenSessionsLinesComeInTheDocumentedOrder
//   A6 timeText says "today" for yesterday (or drops 24h clock)  -> testTimeTextSaysTodayYesterdayOrTheDate
//   A7 result code mapped to the wrong sentence                 -> testResultCodesHaveTheirOwnSentences, testNotSavedSaysWhatDidNotHappenForEachKindOfRequest
//   A8 sharing_unavailable ignores the health                   -> testSharingUnavailableSpeaksTheHealth
//   A9 an unknown code throws or goes blank                     -> testUnknownCodesSayTheyCannotBeShown, testUnknownResultCodeIsNamedInTheLine
//   A10 a chip/VoiceOver/confirmation word changes               -> testTheChipAndVoiceOverWords, testTheConfirmationAndSettingsCopyIsExact
//   A11 a mark code's effect changes, or the confirmation text disagrees with it -> testTheSettingsConfirmationAgreesWithWhatEachMarkCodeDoes
//   A12 the confirmation says "recovered records" again          -> testTheSettingsConfirmationDoesNotSayRecoveredRecords
//   A13 the not-saved line shown for another health, or not at all -> testThePopoverSaysTheLastChangeWasNotSavedOnlyForNotSaved
final class AccessCopyTests: XCTestCase {

    private let now = DSS.now
    private let cal = DSS.calendar

    private func lines(_ b: SharingBlockerWire) -> [String] { AccessCopy.blockerLines(b, now: now, calendar: cal) }
    private func line(_ m: SharingMarkWire) -> String { AccessCopy.markLine(m, now: now, calendar: cal) }

    // MARK: Chip and VoiceOver

    func testTheChipAndVoiceOverWords() {
        XCTAssertEqual(AccessCopy.chipText(.macOnly), "Mac only")
        XCTAssertEqual(AccessCopy.chipText(.read), "Devices: read")
        XCTAssertEqual(AccessCopy.chipText(.send), "Devices: send")
        XCTAssertEqual(AccessCopy.accessibilityLabel, "Device access")
        XCTAssertEqual(AccessCopy.accessibilityValue(.macOnly), "Kept on this Mac")
        XCTAssertEqual(AccessCopy.accessibilityValue(.read), "Your devices can read")
        XCTAssertEqual(AccessCopy.accessibilityValue(.send), "Your devices can read and send")
        XCTAssertEqual(AccessCopy.accessibilityHint(action: .share), "Shows why and lets you change it")
        XCTAssertEqual(AccessCopy.accessibilityHint(action: .keep), "Shows why and lets you change it")
        XCTAssertEqual(AccessCopy.accessibilityHint(action: .none), "Shows why")
        XCTAssertEqual(AccessCopy.glyph(.macOnly), "lock.laptopcomputer")
        XCTAssertEqual(AccessCopy.glyph(.read), "ipad.and.iphone")
        XCTAssertEqual(AccessCopy.glyph(.send), "ipad.and.iphone")
        XCTAssertEqual(AccessCopy.sidebarLockDescription, "Kept on this Mac")
    }

    func testHeadlines() {
        XCTAssertEqual(AccessCopy.headline(.macOnly), "Kept on this Mac")
        XCTAssertEqual(AccessCopy.headline(.read), "Your devices can read this session")
        XCTAssertEqual(AccessCopy.headline(.send), "Your devices can read and send here")
    }

    // MARK: Time

    func testTimeTextSaysTodayYesterdayOrTheDate() {
        XCTAssertEqual(AccessCopy.timeText(DSS.date(12, 4, 9, 14), now: now, calendar: cal), "today 9:14")
        XCTAssertEqual(AccessCopy.timeText(DSS.date(12, 4, 0, 5), now: now, calendar: cal), "today 0:05", "a 24-hour clock, minutes padded")
        XCTAssertEqual(AccessCopy.timeText(DSS.date(12, 3, 16, 2), now: now, calendar: cal), "yesterday 16:02")
        XCTAssertEqual(AccessCopy.timeText(DSS.date(12, 3, 23, 59), now: now, calendar: cal), "yesterday 23:59",
                       "the last minute of yesterday is still yesterday")
        let later = DSS.date(12, 6, 12, 0)
        XCTAssertEqual(AccessCopy.timeText(DSS.date(12, 3, 9, 14), now: later, calendar: cal), "Dec 3, 9:14")
        XCTAssertEqual(AccessCopy.timeText(DSS.date(12, 2, 7, 45), now: now, calendar: cal), "Dec 2, 7:45")
    }

    func testTimeTextFollowsTheCalendarsTimeZone() {
        var chicago = DSS.calendar
        chicago.timeZone = TimeZone(identifier: "America/Chicago")!
        // 2026-12-04 03:30 UTC is 21:30 on Dec 3 in Chicago (UTC-6); "now" is Dec 4 12:00 UTC = 06:00 Dec 4 there.
        let when = DSS.date(12, 4, 3, 30)
        XCTAssertEqual(AccessCopy.timeText(when, now: now, calendar: chicago), "yesterday 21:30")
        XCTAssertEqual(AccessCopy.timeText(when, now: now, calendar: cal), "today 3:30")
    }

    // MARK: Blockers

    func testEveryBlockerCodeSaysItsOwnSentence() {
        let at = DSS.date(12, 4, 8, 5)
        let cases: [(SharingBlockerWire, [String])] = [
            (.init(code: .remoteShell, at: at, env: "production"), ["Followed a remote shell (production), today 8:05."]),
            (.init(code: .remoteShell, at: at), ["Followed a remote shell, today 8:05."]),
            (.init(code: .remoteShell, env: "production"), ["Followed a remote shell (production)."]),
            (.init(code: .remoteShell, env: ""), ["Followed a remote shell."]),
            (.init(code: .remoteShellFollowing), ["Following a remote shell now."]),
            (.init(code: .propagated, at: DSS.date(12, 3, 16, 2)),
             ["Got text from a session that is kept on this Mac, yesterday 16:02."]),
            (.init(code: .propagated), ["Got text from a session that is kept on this Mac."]),
            (.init(code: .workItem), ["Started from a Teri work item."]),
            (.init(code: .seeded), ["Started with context from another session."]),
            (.init(code: .resumedSensitive), ["Resumed from a conversation that was kept on this Mac."]),
            (.init(code: .recordRecovery), ["Marked while Nostromo was recovering lost records."]),
            (.init(code: .noReasonRecorded), ["Marked before Nostromo recorded reasons."]),
            (.init(code: .keptByYou, at: DSS.date(12, 4, 10, 0)), ["Kept on this Mac by you, today 10:00."]),
            (.init(code: .keptByYou), ["Kept on this Mac by you."]),
            (.init(code: .protectedRepo, repo: "admin-portal"),
             ["admin-portal is a protected repository on this Mac.",
              "To share it, add it to phi_repos_exempt in this Mac's config and restart."]),
            (.init(code: .protectedRepo),
             ["This repository is a protected repository on this Mac.",
              "To share it, add it to phi_repos_exempt in this Mac's config and restart."]),
            (.init(code: .hostNotSharing), ["This Mac doesn't share transcripts (share_transcripts is off)."]),
            (.init(code: .workEgress), ["This Mac sends only metadata to Tokyo, so devices can't open its sessions."]),
            (.init(code: .sensitiveListUnreadable),
             ["Nostromo can't read its list of sensitive sessions, so everything is kept on this Mac."]),
            (.init(code: .sharingChoicesUnreadable),
             ["Nostromo can't read its list of sharing choices, so everything is kept on this Mac."]),
        ]
        for (blocker, expected) in cases {
            XCTAssertEqual(lines(blocker), expected, "\(blocker.code) \(blocker)")
        }
    }

    func testEveryBlockerCodeIsCovered() {
        // A new code added to the wire must get a sentence here, or this list (and the one above) is stale.
        let all: [SharingBlockerCode] = [.remoteShell, .remoteShellFollowing, .propagated, .workItem, .seeded,
                                         .resumedSensitive, .recordRecovery, .noReasonRecorded, .keptByYou,
                                         .protectedRepo, .hostNotSharing, .workEgress, .sensitiveListUnreadable,
                                         .sharingChoicesUnreadable, .unknown]
        for code in all {
            XCTAssertFalse(lines(.init(code: code)).isEmpty, "\(code) says something")
            for text in lines(.init(code: code)) { XCTAssertFalse(text.isEmpty, "\(code)") }
        }
    }

    // MARK: Marks

    func testEveryMarkCodeHasItsPhraseAndTheMarkedSentence() {
        let at = DSS.date(12, 4, 9, 14)
        let cases: [(SharingMarkCode, String?, String)] = [
            (.remoteShell, "production", "followed a remote shell (production)"),
            (.remoteShell, nil, "followed a remote shell"),
            (.propagated, nil, "got text from a session that is kept on this Mac"),
            (.workItem, nil, "started from a Teri work item"),
            (.seeded, nil, "started with context from another session"),
            (.restricted, nil, "a restricted session"),
            (.builtInAgent, nil, "a built-in assistant"),
            (.resumedSensitive, nil, "resumed from a conversation that was kept on this Mac"),
            (.recordRecovery, nil, "while Nostromo was recovering lost records"),
            (.noReasonRecorded, nil, "before Nostromo recorded reasons"),
        ]
        for (code, env, phrase) in cases {
            let withTime = SharingMarkWire(code: code, at: at, env: env)
            XCTAssertEqual(AccessCopy.markPhrase(withTime), phrase, "\(code) phrase")
            XCTAssertEqual(line(withTime), "Marked: \(phrase), today 9:14.", "\(code) with a time")
            XCTAssertEqual(line(SharingMarkWire(code: code, env: env)), "Marked: \(phrase).", "\(code) without a time")
        }
    }

    // MARK: Send lines, presence, uplink

    func testSendLines() {
        XCTAssertEqual(AccessCopy.sendLine(.focusSwitchOff),
                       "Devices can't send here: messages from devices are switched off for this focus.")
        XCTAssertEqual(AccessCopy.sendLine(.noDeviceAccepted),
                       "No device is accepted on this Mac (Nostromo \u{25B8} Devices\u{2026}).")
        XCTAssertEqual(AccessCopy.sendLine(.unknown), "Devices can't send here for a reason this version can't show.")
    }

    func testThePresenceLineNamesWhoIsOpenHere() {
        XCTAssertNil(AccessCopy.presenceLine([]))
        XCTAssertEqual(AccessCopy.presenceLine(["iPhone"]), "iPhone is open here.")
        XCTAssertEqual(AccessCopy.presenceLine(["iPhone", "iPad"]), "iPhone and iPad are open here.")
        XCTAssertEqual(AccessCopy.presenceLine(["iPhone", "iPad", "Watch"]), "iPhone, iPad and Watch are open here.")
    }

    func testTheUplinkLine() {
        XCTAssertEqual(AccessCopy.uplinkLine, "Devices can't reach this Mac right now: not connected to Tokyo.")
    }

    // MARK: Unknown codes

    func testUnknownCodesSayTheyCannotBeShown() {
        XCTAssertEqual(lines(.init(code: .unknown)), ["Kept on this Mac for a reason this version can't show."])
        XCTAssertEqual(line(.init(code: .unknown)), "Marked: for a reason this version can't show.")
        XCTAssertEqual(AccessCopy.sendLine(.unknown), "Devices can't send here for a reason this version can't show.")
    }

    // MARK: popoverLines

    func testThePopoverListsEveryBlockerNotOnlyTheFirst() {
        let session = DSS.session(access: .macOnly, action: .share, blockers: [
            .init(code: .keptByYou, at: DSS.date(12, 4, 8, 0)),
            .init(code: .protectedRepo, repo: "admin-portal"),
            .init(code: .remoteShellFollowing),
        ])
        let out = AccessCopy.popoverLines(session, presence: [], uplinkConnected: true, now: now, calendar: cal)
        XCTAssertEqual(out, [
            "Kept on this Mac",
            "Kept on this Mac by you, today 8:00.",
            "admin-portal is a protected repository on this Mac.",
            "To share it, add it to phi_repos_exempt in this Mac's config and restart.",
            "Following a remote shell now.",
        ])
    }

    func testAKeptSessionShowsNeitherSharedNorMarksNorSendLinesNorPresence() {
        let session = DSS.session(access: .macOnly, shared: .byDefault, action: .share,
                                  blockers: [.init(code: .workItem)],
                                  marks: [.init(code: .workItem, at: DSS.date(12, 4, 9, 14))],
                                  sendBlockers: [.focusSwitchOff], sharedAt: DSS.date(12, 4, 9, 0))
        let out = AccessCopy.popoverLines(session, presence: ["iPhone"], uplinkConnected: true, now: now, calendar: cal)
        XCTAssertEqual(out, ["Kept on this Mac", "Started from a Teri work item."])
    }

    func testAKeptSessionStillSaysWhenTheUplinkIsDown() {
        let session = DSS.session(access: .macOnly, blockers: [.init(code: .seeded)])
        let out = AccessCopy.popoverLines(session, presence: [], uplinkConnected: false, now: now, calendar: cal)
        XCTAssertEqual(out, ["Kept on this Mac", "Started with context from another session.", AccessCopy.uplinkLine])
    }

    func testAnOpenSessionsLinesComeInTheDocumentedOrder() {
        let session = DSS.session(access: .read, shared: .byDefault, action: .keep,
                                  marks: [.init(code: .seeded, at: DSS.date(12, 3, 7, 45)), .init(code: .workItem)],
                                  sendBlockers: [.focusSwitchOff, .noDeviceAccepted])
        let out = AccessCopy.popoverLines(session, presence: ["iPhone", "iPad"], uplinkConnected: false, now: now, calendar: cal)
        XCTAssertEqual(out, [
            "Your devices can read this session",
            "Shared by default.",
            "Marked: started with context from another session, yesterday 7:45.",
            "Marked: started from a Teri work item.",
            "Devices can't send here: messages from devices are switched off for this focus.",
            "No device is accepted on this Mac (Nostromo \u{25B8} Devices\u{2026}).",
            "iPhone and iPad are open here.",
            "Devices can't reach this Mac right now: not connected to Tokyo.",
        ])
    }

    func testASessionSharedByYouSaysWhenYouSharedIt() {
        let session = DSS.session(access: .send, shared: .byYou, action: .keep, sharedAt: DSS.date(12, 3, 9, 30))
        let out = AccessCopy.popoverLines(session, presence: ["iPhone"], uplinkConnected: true, now: now, calendar: cal)
        XCTAssertEqual(out, ["Your devices can read and send here",
                             "Shared with your devices by you, yesterday 9:30.",
                             "iPhone is open here."])
    }

    func testAnOpenSessionNotSharedByAnyoneHasOnlyTheHeadlineAndWhoIsHere() {
        let session = DSS.session(access: .send, shared: .none, action: .keep)
        XCTAssertEqual(AccessCopy.popoverLines(session, presence: [], uplinkConnected: true, now: now, calendar: cal),
                       ["Your devices can read and send here"])
    }

    // MARK: Results

    func testResultCodesHaveTheirOwnSentences() {
        XCTAssertEqual(AccessCopy.resultLine(code: "not_overridable", kind: .share), "This session can't be shared from here.")
        XCTAssertEqual(AccessCopy.resultLine(code: "gesture_required", kind: .share), "Click Share yourself to share this session.")
        XCTAssertEqual(AccessCopy.resultLine(code: "gesture_required", kind: .setting), "Click Share yourself to share this session.")
    }

    func testNotSavedSaysWhatDidNotHappenForEachKindOfRequest() {
        XCTAssertEqual(AccessCopy.resultLine(code: "not_saved", kind: .keep),
                       "Kept on this Mac until Nostromo restarts: couldn't save.")
        XCTAssertEqual(AccessCopy.resultLine(code: "not_saved", kind: .share), "Couldn't save, so this session was not shared.")
        XCTAssertEqual(AccessCopy.resultLine(code: "not_saved", kind: .setting), "Couldn't save, so the setting did not change.")
    }

    func testSharingUnavailableSpeaksTheHealth() {
        XCTAssertEqual(AccessCopy.resultLine(code: "sharing_unavailable", kind: .share, health: .sensitiveListUnreadable),
                       "Nostromo can't read its list of sensitive sessions, so everything is kept on this Mac.")
        XCTAssertEqual(AccessCopy.resultLine(code: "sharing_unavailable", kind: .setting, health: .sharingChoicesUnreadable),
                       "Nostromo can't read its list of sharing choices, so everything is kept on this Mac.")
        XCTAssertEqual(AccessCopy.resultLine(code: "sharing_unavailable", kind: .share, health: .notSaved),
                       "Nostromo couldn't save its sharing choices, so they hold only until it restarts.")
        XCTAssertEqual(AccessCopy.resultLine(code: "sharing_unavailable", kind: .share, health: .unknown),
                       "Sharing isn't available right now.")
        XCTAssertEqual(AccessCopy.resultLine(code: "sharing_unavailable", kind: .share, health: .ok),
                       "Sharing isn't available right now.", "a health that is fine still gets a sentence")
    }

    func testUnknownResultCodeIsNamedInTheLine() {
        XCTAssertEqual(AccessCopy.resultLine(code: "disk_on_fire", kind: .share), "Couldn't change this: disk_on_fire.")
        XCTAssertEqual(AccessCopy.resultLine(code: "unknown", kind: .keep), "Couldn't change this: unknown.")
    }

    func testHealthLines() {
        XCTAssertNil(AccessCopy.healthLine(.ok))
        XCTAssertEqual(AccessCopy.healthLine(.unknown), "Sharing isn't available right now.")
        XCTAssertNotNil(AccessCopy.healthLine(.notSaved))
    }

    // MARK: Buttons, confirmations and Settings (exact copy)

    func testTheConfirmationAndSettingsCopyIsExact() {
        XCTAssertEqual(AccessCopy.shareButton, "Share with My Devices\u{2026}")
        XCTAssertEqual(AccessCopy.keepButton, "Keep on This Mac")
        XCTAssertEqual(AccessCopy.confirmShareTitle, "Share this session with your devices?")
        XCTAssertEqual(AccessCopy.confirmShareBody,
                       "Your iPhone and iPad will be able to open it, including its recent history (up to the last 20 turns).")
        XCTAssertEqual(AccessCopy.productionShellBold, "It contains output from a production shell.")
        XCTAssertEqual(AccessCopy.productionShellRest,
                       "Secrets, SSNs and dates of birth are masked; names and record numbers are not.")
        XCTAssertEqual(AccessCopy.cancel, "Cancel")
        XCTAssertEqual(AccessCopy.share, "Share")

        XCTAssertEqual(AccessCopy.settingTitle, "Share sessions with my devices")
        XCTAssertEqual(AccessCopy.settingExplanation,
                       "Your iPhone and iPad can open sessions on this Mac, including ones marked sensitive. Sessions that showed remote-shell output, built-in assistants, protected repositories and sessions you keep on this Mac stay here.")
        XCTAssertEqual(AccessCopy.subSettingTitle, "Also share sessions that have shown remote-shell output")
        XCTAssertEqual(AccessCopy.unreasonedLine, "Older marks with no recorded reason are also shared (set in this Mac's config).")
        XCTAssertEqual(AccessCopy.confirmSettingTitle, "Share sessions with your devices?")
        XCTAssertEqual(AccessCopy.confirmSettingBody,
                       "This opens sessions that are marked only for a Teri work item, for seeded context, or because they were resumed from or got text from a session with such a reason. It does not open sessions that showed remote-shell output, sessions with no recorded reason (including after a lost record), sessions in protected repositories, the built-in focuses, or sessions you chose to keep on this Mac.")
        XCTAssertEqual(AccessCopy.turnOn, "Turn On")
        XCTAssertEqual(AccessCopy.confirmSubTitle, "Also share sessions with production shell output?")
        XCTAssertEqual(AccessCopy.confirmSubBody,
                       "Production shell output may be in those sessions, including their recent history (up to the last 20 turns). Secrets, SSNs and dates of birth are masked; names and record numbers are not.")
        XCTAssertEqual(AccessCopy.notSavedLine, "The last change was not saved. What is shown is what Nostromo is doing now.")
        XCTAssertEqual(AccessCopy.shareThem, "Share Them")
        XCTAssertEqual(AccessCopy.needsNewerDaemon, "Needs a newer Nostromo daemon")
        XCTAssertEqual(AccessCopy.daemonNotConnected, "Daemon not connected")
        XCTAssertEqual(AccessCopy.workEgressLine, "This Mac sends only metadata to Tokyo, so devices can't open its sessions.")
        XCTAssertEqual(AccessCopy.noPrimaryLine, "This Mac isn't connected to a primary.")
    }

    // MARK: What turning the setting on does, per mark code

    /// What the setting does to a session marked for `code`, and the words the confirmation uses for it. An
    /// exhaustive switch with no default: a new code does not compile here until someone decides.
    private func expectedEffect(_ code: SharingMarkCode) -> (effect: AccessCopy.SettingEffect, words: String?) {
        switch code {
        case .workItem:         return (.opens, "Teri work item")
        case .seeded:           return (.opens, "seeded context")
        case .propagated:       return (.opens, "got text")
        case .resumedSensitive: return (.opens, "resumed")
        case .remoteShell:      return (.held, "remote-shell output")
        case .noReasonRecorded: return (.held, "no recorded reason")
        case .recordRecovery:   return (.held, "lost record")
        case .restricted:       return (.held, "protected repositories")
        case .builtInAgent:     return (.held, "built-in focuses")
        case .unknown:          return (.held, nil)   // a reason this app does not know stays on this Mac
        }
    }

    /// The confirmation's two halves: what it opens, and what it does not.
    private func settingBodyParts(_ body: String) -> (opens: String, held: String)? {
        let parts = body.components(separatedBy: "It does not open ")
        guard parts.count == 2 else { return nil }
        return (parts[0], parts[1])
    }

    func testTheSettingsConfirmationAgreesWithWhatEachMarkCodeDoes() throws {
        let parts = try XCTUnwrap(settingBodyParts(AccessCopy.confirmSettingBody),
                                  "the text has an opens part and an \"It does not open\" part")
        for code in SharingMarkCode.allCases {
            let expected = expectedEffect(code)
            XCTAssertEqual(AccessCopy.settingEffect(code), expected.effect, "\(code): what the setting does")
            guard let words = expected.words else { continue }
            switch expected.effect {
            case .opens:
                XCTAssertTrue(parts.opens.contains(words), "\(code) is opened, so the opening part says \"\(words)\"")
                XCTAssertFalse(parts.held.contains(words), "\(code) is opened, so the held part does not say \"\(words)\"")
            case .held:
                XCTAssertTrue(parts.held.contains(words), "\(code) stays on this Mac, so the held part says \"\(words)\"")
                XCTAssertFalse(parts.opens.contains(words), "\(code) stays on this Mac, so the opening part does not say \"\(words)\"")
            }
        }
        XCTAssertTrue(parts.held.contains("keep on this Mac"), "sessions the person keeps on this Mac stay there")
    }

    func testTheSettingsConfirmationClassifiesExactlyTheseCodes() {
        // The table, exactly: a new code is a decision, taken here and in the confirmation's words.
        let opened = SharingMarkCode.allCases.filter { AccessCopy.settingEffect($0) == .opens }
        XCTAssertEqual(Set(opened.map(\.rawValue)), ["work_item", "seeded", "propagated", "resumed_sensitive"])
        let held = SharingMarkCode.allCases.filter { AccessCopy.settingEffect($0) == .held }
        XCTAssertEqual(Set(held.map(\.rawValue)),
                       ["remote_shell", "no_reason_recorded", "record_recovery", "restricted", "built_in_agent", "unknown"])
        XCTAssertEqual(opened.count + held.count, SharingMarkCode.allCases.count)
    }

    func testTheSettingsConfirmationDoesNotSayRecoveredRecords() {
        XCTAssertFalse(AccessCopy.confirmSettingBody.localizedCaseInsensitiveContains("recovered records"))
        XCTAssertFalse(AccessCopy.confirmSettingBodyWithShell.localizedCaseInsensitiveContains("recovered records"))
    }

    func testTheTextWhenTheRemoteShellOptionIsOnNamesProductionShellsAndKeepsTheRestOfTheClosedList() throws {
        let text = AccessCopy.confirmSettingBodyWithShell
        XCTAssertTrue(text.contains("production shell"))
        XCTAssertFalse(text.contains("It does not open sessions that showed remote-shell output"))
        let parts = try XCTUnwrap(settingBodyParts(text), "it still has an \"It does not open\" part")
        XCTAssertTrue(parts.held.contains("no recorded reason"))
        XCTAssertTrue(parts.held.contains("protected repositories"))
        XCTAssertTrue(parts.held.contains("built-in focuses"))
        XCTAssertTrue(parts.held.contains("keep on this Mac"))
    }

    // MARK: The not-saved line

    func testThePopoverSaysTheLastChangeWasNotSavedOnlyForNotSaved() {
        let session = DSS.session("gate", access: .read, shared: .byDefault, action: .keep)
        let ok = AccessCopy.popoverLines(session, presence: ["iPhone"], uplinkConnected: false, health: .ok, now: now, calendar: cal)
        XCTAssertFalse(ok.contains(AccessCopy.notSavedLine))
        for health in [SharingHealth.sensitiveListUnreadable, .sharingChoicesUnreadable, .unknown] {
            XCTAssertEqual(AccessCopy.popoverLines(session, presence: ["iPhone"], uplinkConnected: false, health: health, now: now, calendar: cal),
                           ok, "health \(health) adds no line to the popover")
        }
        let notSaved = AccessCopy.popoverLines(session, presence: ["iPhone"], uplinkConnected: false, health: .notSaved, now: now, calendar: cal)
        XCTAssertEqual(notSaved, ok + [AccessCopy.notSavedLine], "one line, after the others")
        XCTAssertEqual(notSaved.filter { $0 == AccessCopy.notSavedLine }.count, 1)
    }

    func testTheNotSavedLineShowsForAKeptSessionToo() {
        let kept = DSS.session("gate", access: .macOnly, action: .share, blockers: [.init(code: .keptByYou)])
        XCTAssertTrue(AccessCopy.popoverLines(kept, presence: [], uplinkConnected: true, health: .notSaved, now: now, calendar: cal)
            .contains(AccessCopy.notSavedLine))
        XCTAssertFalse(AccessCopy.popoverLines(kept, presence: [], uplinkConnected: true, now: now, calendar: cal)
            .contains(AccessCopy.notSavedLine), "health defaults to ok")
    }

    // MARK: Settings disabled reasons

    func testSettingsDisabledReasonFollowsFeatureConnectionAvailabilityAndHealth() {
        func reason(feature: Bool = true, connected: Bool = true, _ state: DeviceSharingStateWire?) -> String? {
            AccessCopy.settingsDisabledReason(featurePresent: feature, connected: connected, state: state)
        }
        XCTAssertEqual(reason(feature: false, DSS.state()), "Needs a newer Nostromo daemon")
        XCTAssertEqual(reason(feature: false, connected: false, nil), "Needs a newer Nostromo daemon", "no feature wins over no connection")
        XCTAssertEqual(reason(connected: false, DSS.state()), "Daemon not connected")
        XCTAssertEqual(reason(nil), "Daemon not connected")
        XCTAssertEqual(reason(DSS.state(available: .workEgress)), AccessCopy.workEgressLine)
        XCTAssertEqual(reason(DSS.state(available: .noUplink)), "This Mac isn't connected to a primary.")
        XCTAssertEqual(reason(DSS.state(available: .unknown)), "Sharing isn't available right now.")
        XCTAssertEqual(reason(DSS.state(health: .sensitiveListUnreadable)),
                       "Nostromo can't read its list of sensitive sessions, so everything is kept on this Mac.")
        XCTAssertEqual(reason(DSS.state(health: .sharingChoicesUnreadable)),
                       "Nostromo can't read its list of sharing choices, so everything is kept on this Mac.")
        XCTAssertEqual(reason(DSS.state(health: .notSaved)),
                       "Nostromo couldn't save its sharing choices, so they hold only until it restarts.")
        XCTAssertEqual(reason(DSS.state(health: .unknown)), "Sharing isn't available right now.")
        XCTAssertNil(reason(DSS.state()), "everything fine: the controls work")
    }
}
