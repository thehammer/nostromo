import XCTest
import Foundation

// What the environment-access prompts say (`EnvAccessWording`) and how the store behaves around them
// (`EnvAccessStore`): the confirm sheet, the policy sheet and the watcher notices (G3).
//
// Everything time-dependent runs on an injected clock; nothing here sleeps or reads the wall clock.

// MARK: - Helpers

private func request(envClass: String = "production", access: String = "read", hostClass: String = "portal database",
                     launcher: String = "staging-db", ttl: Int = 900, focusTag: String? = "cody-fixture",
                     requestId: String = "req-1") -> EnvTunnelConfirmRequest {
    EnvTunnelConfirmRequest(requestId: requestId, tunnelId: "tunnel-1", envClass: envClass, access: access,
                            hostClass: hostClass, launcher: launcher, ttlSecs: ttl, focusTag: focusTag,
                            expiresAt: "2026-12-16T15:02:00Z")
}

private func noFocus(_ tag: String) -> String? { nil }

private func previewTunnel(id: String = "staging-portal-read", envClass: String = "staging", access: String = "read",
                           hostClass: String = "portal database", ttl: Int = 3600) -> EnvPolicyPreviewTunnel {
    EnvPolicyPreviewTunnel(id: id, envClass: envClass, access: access, hostClass: hostClass, ttlSecs: ttl)
}

private func preview(id: String = "preview-1", state: String = "loaded", reason: String? = nil,
                     tunnels: Int = 2, launchers: Int = 1) -> EnvPolicyPreview {
    EnvPolicyPreview(previewId: id, state: state, reason: reason,
                     tunnels: (0..<tunnels).map { previewTunnel(id: "tunnel-\($0)") },
                     launchers: (0..<launchers).map {
                         EnvPolicyPreviewLauncher(name: "launcher-\($0)", tunnels: ["tunnel-0"], hashChanged: false)
                     })
}

private func policyState(_ state: String, reason: String? = nil, refused: String? = nil) -> EnvPolicyState {
    EnvPolicyState(state: state, reason: reason, refused: refused)
}

// MARK: - Wording

final class EnvAccessWordingTests: XCTestCase {

    // MARK: Minutes

    func testMinutesAreWholeMinutesRoundedUpWithASingularForOne() {
        XCTAssertEqual(EnvAccessWording.minutes(900), "15 minutes")
        XCTAssertEqual(EnvAccessWording.minutes(1800), "30 minutes")
        XCTAssertEqual(EnvAccessWording.minutes(3600), "60 minutes")
        XCTAssertEqual(EnvAccessWording.minutes(60), "1 minute")
        XCTAssertEqual(EnvAccessWording.minutes(120), "2 minutes")
    }

    func testAPartialMinuteRoundsUpNeverDown() {
        XCTAssertEqual(EnvAccessWording.minutes(1), "1 minute")
        XCTAssertEqual(EnvAccessWording.minutes(59), "1 minute")
        XCTAssertEqual(EnvAccessWording.minutes(61), "2 minutes")
        XCTAssertEqual(EnvAccessWording.minutes(901), "16 minutes")
    }

    // MARK: Sheet model

    func testTheProductionReadSheetSaysEverythingTheOperatorDecidesOn() throws {
        let model = try XCTUnwrap(EnvAccessWording.sheetModel(for: request(), focusName: { _ in "Cody" }))
        XCTAssertEqual(model.title, "Open a production database connection?")
        XCTAssertEqual(model.rows.map(\.text), [
            "Environment: Production",
            "Access: Read-only",
            "Database: portal database",
            "Launcher: staging-db",
            "Asked by: Cody",
            "Closes after: 15 minutes",
        ])
        XCTAssertEqual(model.rows.map(\.label), ["Environment", "Access", "Database", "Launcher", "Asked by", "Closes after"])
        XCTAssertEqual(model.footer, "Nothing else is shown here on purpose: no command or query text.")
        XCTAssertEqual(model.openTitle, "Open for 15 minutes")
        XCTAssertEqual(model.denyTitle, "Deny")
        XCTAssertTrue(model.isProduction)
    }

    func testTheStagingWriteSheetSaysStagingAndReadAndWrite() throws {
        let model = try XCTUnwrap(EnvAccessWording.sheetModel(
            for: request(envClass: "staging", access: "write", ttl: 1800), focusName: { _ in "Cody" }))
        XCTAssertEqual(model.title, "Open a staging database connection?")
        XCTAssertEqual(Array(model.rows.map(\.text).prefix(2)), ["Environment: Staging", "Access: Read and write"])
        XCTAssertEqual(model.rows.last?.text, "Closes after: 30 minutes")
        XCTAssertEqual(model.openTitle, "Open for 30 minutes")
        XCTAssertFalse(model.isProduction)
    }

    func testEveryClassAndAccessCombinationIsWordedTruthfully() throws {
        let cases: [(String, String, String, String, Bool)] = [
            ("production", "read", "Production", "Read-only", true),
            ("production", "write", "Production", "Read and write", true),
            ("staging", "read", "Staging", "Read-only", false),
            ("staging", "write", "Staging", "Read and write", false),
        ]
        for (cls, access, className, accessWords, isProduction) in cases {
            let model = try XCTUnwrap(EnvAccessWording.sheetModel(for: request(envClass: cls, access: access),
                                                                  focusName: noFocus), "\(cls)/\(access)")
            XCTAssertEqual(model.rows[0].text, "Environment: \(className)", "\(cls)/\(access)")
            XCTAssertEqual(model.rows[1].text, "Access: \(accessWords)", "\(cls)/\(access)")
            XCTAssertEqual(model.isProduction, isProduction, "\(cls)/\(access)")
            XCTAssertTrue(model.title.hasPrefix(isProduction ? "Open a production" : "Open a staging"), model.title)
        }
    }

    func testTheOpenButtonNamesTheTimeTheConnectionStaysOpen() throws {
        for (ttl, title) in [(900, "Open for 15 minutes"), (60, "Open for 1 minute"), (61, "Open for 2 minutes")] {
            let model = try XCTUnwrap(EnvAccessWording.sheetModel(for: request(ttl: ttl), focusName: noFocus))
            XCTAssertEqual(model.openTitle, title)
            XCTAssertEqual(model.rows.last?.text, "Closes after: \(EnvAccessWording.minutes(ttl))")
        }
    }

    func testAnUnknownClassAccessOrANonPositiveTtlHasNoSheetAtAll() {
        XCTAssertNil(EnvAccessWording.sheetModel(for: request(envClass: "qa"), focusName: noFocus))
        XCTAssertNil(EnvAccessWording.sheetModel(for: request(envClass: "Production"), focusName: noFocus))
        XCTAssertNil(EnvAccessWording.sheetModel(for: request(envClass: ""), focusName: noFocus))
        XCTAssertNil(EnvAccessWording.sheetModel(for: request(access: "admin"), focusName: noFocus))
        XCTAssertNil(EnvAccessWording.sheetModel(for: request(access: ""), focusName: noFocus))
        XCTAssertNil(EnvAccessWording.sheetModel(for: request(ttl: 0), focusName: noFocus))
        XCTAssertNil(EnvAccessWording.sheetModel(for: request(ttl: -60), focusName: noFocus))
    }

    // MARK: Asked by

    func testAskedByIsTheFocusNameTheAppKnowsFor() throws {
        var asked: [String] = []
        let model = try XCTUnwrap(EnvAccessWording.sheetModel(for: request(focusTag: "cody-fixture"),
                                                              focusName: { asked.append($0); return "Cody" }))
        XCTAssertEqual(asked, ["cody-fixture"])
        XCTAssertEqual(model.rows[4].text, "Asked by: Cody")
    }

    func testAskedByFallsBackToTheTagWhenTheAppDoesNotKnowTheFocus() throws {
        let model = try XCTUnwrap(EnvAccessWording.sheetModel(for: request(focusTag: "cody-fixture"), focusName: noFocus))
        XCTAssertEqual(model.rows[4].text, "Asked by: cody-fixture")
    }

    func testAskedByWithNoFocusSaysItIsNotANostromoSession() throws {
        var asked = 0
        let model = try XCTUnwrap(EnvAccessWording.sheetModel(for: request(focusTag: nil),
                                                              focusName: { _ in asked += 1; return "Wrong" }))
        XCTAssertEqual(model.rows[4].text, "Asked by: not a Nostromo session")
        XCTAssertEqual(asked, 0, "there is no tag to look up")
    }

    // MARK: Hostile text

    func testTextTheDaemonSendsIsShownAsPlainTextWithoutControlOrBidiCharacters() throws {
        let bidi = ["\u{202A}", "\u{202B}", "\u{202C}", "\u{202D}", "\u{202E}",
                    "\u{2066}", "\u{2067}", "\u{2068}", "\u{2069}"]
        for mark in bidi {
            let model = try XCTUnwrap(EnvAccessWording.sheetModel(
                for: request(hostClass: "portal\(mark)database", launcher: "stag\(mark)ing-db"),
                focusName: { _ in "Co\(mark)dy" }), "U+\(String(mark.unicodeScalars.first!.value, radix: 16))")
            XCTAssertEqual(model.rows[2].text, "Database: portaldatabase")
            XCTAssertEqual(model.rows[3].text, "Launcher: staging-db")
            XCTAssertEqual(model.rows[4].text, "Asked by: Cody")
        }
    }

    func testControlCharactersAreRemovedAndTheTextIsTrimmed() throws {
        let model = try XCTUnwrap(EnvAccessWording.sheetModel(
            for: request(hostClass: "  portal\ndatabase\u{07}\t ", launcher: "\r\nstaging-db\u{0}"), focusName: noFocus))
        XCTAssertEqual(model.rows[2].text, "Database: portaldatabase")
        XCTAssertEqual(model.rows[3].text, "Launcher: staging-db")
        for row in model.rows {
            XCTAssertNil(row.value.unicodeScalars.first { CharacterSet.controlCharacters.contains($0) },
                         "a control character reached \(row.label)")
        }
    }

    func testAHostileFocusNameIsCleanedWhetherItComesFromTheAppOrIsTheTagItself() throws {
        let fromApp = try XCTUnwrap(EnvAccessWording.sheetModel(
            for: request(focusTag: "t"), focusName: { _ in "Cody\u{202E}\nfdp.exe" }))
        XCTAssertEqual(fromApp.rows[4].text, "Asked by: Codyfdp.exe")
        let tag = try XCTUnwrap(EnvAccessWording.sheetModel(for: request(focusTag: "cody\u{202E}-tag\n"), focusName: noFocus))
        XCTAssertEqual(tag.rows[4].text, "Asked by: cody-tag")
    }

    func testLongTextIsCappedAtSixtyCharactersWithAnEllipsis() throws {
        let long = String(repeating: "a", count: 200)
        let model = try XCTUnwrap(EnvAccessWording.sheetModel(
            for: request(hostClass: long, launcher: long), focusName: { _ in long }))
        for (index, label) in [(2, "Database: "), (3, "Launcher: "), (4, "Asked by: ")] {
            let value = model.rows[index].value
            XCTAssertTrue(value.hasSuffix("…"), "\(label) not truncated with an ellipsis: \(value)")
            XCTAssertTrue(value.hasPrefix(String(repeating: "a", count: 59)), label)
            XCTAssertLessThanOrEqual(value.count, 61, "\(label) is not capped")
            XCTAssertEqual(model.rows[index].text, "\(label)\(value)")
        }
    }

    func testTextAtTheCapIsNotTruncated() throws {
        let exactly = String(repeating: "b", count: 60)
        let model = try XCTUnwrap(EnvAccessWording.sheetModel(for: request(hostClass: exactly), focusName: noFocus))
        XCTAssertEqual(model.rows[2].text, "Database: \(exactly)")
    }

    // MARK: Toasts

    func testTheToastForEveryOutcomeAndBothClasses() {
        let production = request(envClass: "production", ttl: 900)
        let staging = request(envClass: "staging", access: "write", ttl: 1800)
        XCTAssertEqual(EnvAccessWording.toast(outcome: "approved", request: production),
                       EnvAccessBanner(message: "Production database connection approved for 15 minutes", severity: .info))
        XCTAssertEqual(EnvAccessWording.toast(outcome: "denied", request: production),
                       EnvAccessBanner(message: "Production database connection denied", severity: .info))
        XCTAssertEqual(EnvAccessWording.toast(outcome: "timed_out", request: production),
                       EnvAccessBanner(message: "Production database connection timed out (no answer in 2 minutes)",
                                       severity: .warning))
        XCTAssertEqual(EnvAccessWording.toast(outcome: "approved", request: staging),
                       EnvAccessBanner(message: "Staging database connection approved for 30 minutes", severity: .info))
        XCTAssertEqual(EnvAccessWording.toast(outcome: "denied", request: staging),
                       EnvAccessBanner(message: "Staging database connection denied", severity: .info))
        XCTAssertEqual(EnvAccessWording.toast(outcome: "timed_out", request: staging),
                       EnvAccessBanner(message: "Staging database connection timed out (no answer in 2 minutes)",
                                       severity: .warning))
    }

    func testOutcomesThatNeedNoMessageHaveNoToast() {
        for outcome in ["operator_gone", "requester_gone", "unknown", "", "exploded"] {
            XCTAssertNil(EnvAccessWording.toast(outcome: outcome, request: request()), outcome)
        }
    }

    // MARK: Reject reasons

    func testEveryRejectReasonCodeHasItsOwnWording() {
        let expected: [(String, String)] = [
            ("not_found", "the policy file could not be opened"),
            ("not_regular_file", "the policy path is not a regular file"),
            ("symlink", "the policy file is a symbolic link"),
            ("owner_not_root", "the policy file is not owned by root"),
            ("writable_by_others", "other users can change the policy file"),
            ("parent_insecure", "the folder holding the policy file is not secure"),
            ("too_large", "the policy file is too large"),
            ("parse_error", "the policy file is not valid TOML"),
            ("schema_error", "the policy file has a wrong or missing setting"),
            ("forbidden_role", "a tunnel uses a database role the policy forbids"),
            ("production_write", "a production tunnel allows writing"),
        ]
        XCTAssertEqual(expected.count, 11)
        for (code, words) in expected {
            XCTAssertEqual(EnvAccessWording.rejectReasonWords(code), words, code)
        }
        XCTAssertEqual(Set(expected.map(\.1)).count, 11, "one wording per code")
    }

    func testAMissingOrUnknownRejectReasonSaysTheAppDoesNotKnowIt() {
        let unknown = "the daemon gave a reason this app does not know"
        XCTAssertEqual(EnvAccessWording.rejectReasonWords(nil), unknown)
        XCTAssertEqual(EnvAccessWording.rejectReasonWords("brand_new_code"), unknown)
        XCTAssertEqual(EnvAccessWording.rejectReasonWords(""), unknown)
    }

    // MARK: Policy status line

    func testThePolicyStatusLineForEveryState() {
        XCTAssertEqual(EnvAccessWording.policyStatusLine(state: nil, counts: nil),
                       "Environment policy status unknown. Choose Check for Changes…")
        XCTAssertEqual(EnvAccessWording.policyStatusLine(state: policyState("loaded"), counts: (tunnels: 3, launchers: 2)),
                       "Environment policy loaded: 3 tunnels, 2 launchers")
        XCTAssertEqual(EnvAccessWording.policyStatusLine(state: policyState("loaded"), counts: (tunnels: 1, launchers: 1)),
                       "Environment policy loaded: 1 tunnel, 1 launcher")
        XCTAssertEqual(EnvAccessWording.policyStatusLine(state: policyState("loaded"), counts: (tunnels: 0, launchers: 0)),
                       "Environment policy loaded: 0 tunnels, 0 launchers")
        XCTAssertEqual(EnvAccessWording.policyStatusLine(state: policyState("loaded"), counts: nil),
                       "Environment policy loaded")
        XCTAssertEqual(EnvAccessWording.policyStatusLine(state: policyState("absent"), counts: nil),
                       "Environment policy not loaded: no policy file is installed")
        XCTAssertEqual(EnvAccessWording.policyStatusLine(state: policyState("rejected", reason: "symlink"), counts: nil),
                       "Environment policy not loaded: the policy file is a symbolic link")
        XCTAssertEqual(EnvAccessWording.policyStatusLine(state: policyState("rejected"), counts: nil),
                       "Environment policy not loaded: the daemon gave a reason this app does not know")
        XCTAssertEqual(EnvAccessWording.policyStatusLine(state: policyState("from_the_future"), counts: nil),
                       "Environment policy not loaded: the daemon gave a state this app does not know")
    }

    func testAnAbsentOrRejectedPolicyNeverClaimsCounts() {
        XCTAssertEqual(EnvAccessWording.policyStatusLine(state: policyState("absent"), counts: (tunnels: 3, launchers: 2)),
                       "Environment policy not loaded: no policy file is installed")
        XCTAssertEqual(EnvAccessWording.policyStatusLine(state: policyState("rejected", reason: "too_large"),
                                                         counts: (tunnels: 3, launchers: 2)),
                       "Environment policy not loaded: the policy file is too large")
    }

    // MARK: Preview lines

    func testAPreviewTunnelLineSaysClassAccessDatabaseAndTime() {
        XCTAssertEqual(EnvAccessWording.previewTunnelLine(previewTunnel()),
                       "staging-portal-read · Staging · Read-only · portal database · 60 minutes")
        XCTAssertEqual(EnvAccessWording.previewTunnelLine(
            previewTunnel(id: "production-portal-read", envClass: "production", access: "read", ttl: 900)),
                       "production-portal-read · Production · Read-only · portal database · 15 minutes")
        XCTAssertEqual(EnvAccessWording.previewTunnelLine(previewTunnel(id: "w", envClass: "staging", access: "write", ttl: 60)),
                       "w · Staging · Read and write · portal database · 1 minute")
    }

    func testAPreviewTunnelWithAnUnknownClassOrAccessSaysUnknownAndNeverEchoesTheRawValue() {
        let line = EnvAccessWording.previewTunnelLine(previewTunnel(id: "t", envClass: "qa-secret-class", access: "godmode"))
        XCTAssertEqual(line, "t · Unknown · Unknown · portal database · 60 minutes")
        XCTAssertFalse(line.contains("qa-secret-class"))
        XCTAssertFalse(line.contains("godmode"))
    }

    func testAPreviewLauncherLineListsTheTunnelsItCanOpenAndFlagsAChangedScriptFromAnOldDaemon() {
        XCTAssertEqual(EnvAccessWording.previewLauncherLine(
            EnvPolicyPreviewLauncher(name: "staging-db", tunnels: ["a"], hashChanged: false)),
                       "staging-db · can open: a")
        XCTAssertEqual(EnvAccessWording.previewLauncherLine(
            EnvPolicyPreviewLauncher(name: "staging-db", tunnels: ["a", "b"], hashChanged: true)),
                       "staging-db · can open: a, b · script changed")
    }

    func testThePreviewHeaderForEveryState() {
        XCTAssertEqual(EnvAccessWording.previewHeader(preview(tunnels: 2, launchers: 1)),
                       "File on disk: 2 tunnels, 1 launcher")
        XCTAssertEqual(EnvAccessWording.previewHeader(preview(tunnels: 1, launchers: 2)),
                       "File on disk: 1 tunnel, 2 launchers")
        XCTAssertEqual(EnvAccessWording.previewHeader(preview(state: "absent", tunnels: 0, launchers: 0)),
                       "File on disk: no policy file is installed")
        XCTAssertEqual(EnvAccessWording.previewHeader(preview(state: "rejected", reason: "parse_error", tunnels: 0, launchers: 0)),
                       "File on disk can't be loaded: the policy file is not valid TOML")
        XCTAssertEqual(EnvAccessWording.previewHeader(preview(state: "rejected", reason: nil, tunnels: 0, launchers: 0)),
                       "File on disk can't be loaded: the daemon gave a reason this app does not know")
    }

    // MARK: Notices

    func testAKilledNoticeNamesTheFocusItWasStartedFrom() {
        let notice = EnvTunnelNotice(kind: .killed, focusTag: "cody-fixture")
        XCTAssertEqual(EnvAccessWording.noticeText(notice, focusName: { _ in "Cody" }),
                       "Stopped an AWS session an agent started outside Nostromo (Cody)")
        XCTAssertEqual(EnvAccessWording.noticeText(notice, focusName: noFocus),
                       "Stopped an AWS session an agent started outside Nostromo (cody-fixture)")
        XCTAssertEqual(EnvAccessWording.noticeText(EnvTunnelNotice(kind: .killed, focusTag: nil), focusName: { _ in "Cody" }),
                       "Stopped an AWS session an agent started outside Nostromo")
    }

    func testASeenNoticeNeverNamesAFocus() {
        let expected = "An AWS session started outside Nostromo"
        XCTAssertEqual(EnvAccessWording.noticeText(EnvTunnelNotice(kind: .seen, focusTag: nil), focusName: noFocus), expected)
        XCTAssertEqual(EnvAccessWording.noticeText(EnvTunnelNotice(kind: .seen, focusTag: "cody-fixture"),
                                                   focusName: { _ in "Cody" }), expected)
    }
}

// MARK: - Store

final class EnvAccessStoreTests: XCTestCase {

    /// A store wired to a recording transport and a clock the test moves.
    private final class Rig {
        var clock = Date(timeIntervalSince1970: 1_800_000_000)
        var sent: [EnvAccessClientMessage] = []
        private(set) var store: EnvAccessStore!
        init() {
            store = EnvAccessStore(transport: { [unowned self] in self.sent.append($0) }, now: { [unowned self] in self.clock })
        }
        func advance(_ seconds: TimeInterval) { clock = clock.addingTimeInterval(seconds) }
        func answers() -> [(requestId: String, approve: Bool)] {
            sent.compactMap {
                if case .confirmAnswer(let id, let approve) = $0 { return (id, approve) }
                return nil
            }
        }
    }

    private func show(_ rig: Rig, _ r: EnvTunnelConfirmRequest = request(),
                      file: StaticString = #filePath, line: UInt = #line) -> EnvTunnelSheetModel? {
        guard case .sheet(let model) = rig.store.present(.request(r), focusName: noFocus) else {
            XCTFail("a valid request should be shown", file: file, line: line)
            return nil
        }
        return model
    }

    // MARK: Showing

    func testAValidRequestIsShownAndNothingIsSent() throws {
        let rig = Rig()
        let presentation = rig.store.present(.request(request()), focusName: { _ in "Cody" })
        let expected = try XCTUnwrap(EnvAccessWording.sheetModel(for: request(), focusName: { _ in "Cody" }))
        XCTAssertEqual(presentation, .sheet(expected))
        XCTAssertEqual(rig.store.pendingRequestId, "req-1")
        XCTAssertTrue(rig.sent.isEmpty, "showing a sheet answers nothing")
    }

    func testTheSheetModelMarksProductionForTheWarningTint() throws {
        let rig = Rig()
        let production = try XCTUnwrap(show(rig, request(envClass: "production", requestId: "p")))
        XCTAssertTrue(production.isProduction)
        XCTAssertTrue(production.title.hasPrefix("Open a production"))
        _ = rig.store.deny(requestId: "p")
        _ = rig.store.resolve(EnvTunnelResolved(requestId: "p", outcome: "denied"))
        let staging = try XCTUnwrap(show(rig, request(envClass: "staging", access: "write", requestId: "s")))
        XCTAssertFalse(staging.isProduction)
        XCTAssertTrue(staging.title.hasPrefix("Open a staging"))
    }

    // MARK: The one-second guard (an agent cannot steal a click)

    func testOpenIsRefusedBeforeASecondHasPassed() {
        let rig = Rig()
        _ = show(rig)
        XCTAssertFalse(rig.store.canOpen(windowIsKey: true), "at 0 s")
        XCTAssertFalse(rig.store.open(requestId: "req-1", windowIsKey: true), "at 0 s")
        rig.advance(0.999)
        XCTAssertFalse(rig.store.canOpen(windowIsKey: true), "at 0.999 s")
        XCTAssertFalse(rig.store.open(requestId: "req-1", windowIsKey: true), "at 0.999 s")
        XCTAssertTrue(rig.sent.isEmpty, "a refused open sends nothing: \(rig.sent)")
        XCTAssertEqual(rig.store.pendingRequestId, "req-1", "the sheet stays up for a later click")
    }

    func testOpenIsAllowedAtExactlyOneSecondWhenTheWindowIsKey() {
        let rig = Rig()
        _ = show(rig)
        rig.advance(EnvAccessStore.openDelay)
        XCTAssertEqual(EnvAccessStore.openDelay, 1)
        XCTAssertTrue(rig.store.canOpen(windowIsKey: true))
        XCTAssertTrue(rig.store.open(requestId: "req-1", windowIsKey: true))
        XCTAssertEqual(rig.sent, [.confirmAnswer(requestId: "req-1", approve: true)])
    }

    func testOpenIsRefusedWhenTheWindowIsNotKeyHoweverLongTheSheetHasBeenUp() {
        let rig = Rig()
        _ = show(rig)
        rig.advance(5)
        XCTAssertFalse(rig.store.canOpen(windowIsKey: false))
        XCTAssertFalse(rig.store.open(requestId: "req-1", windowIsKey: false))
        XCTAssertTrue(rig.sent.isEmpty)
        XCTAssertTrue(rig.store.canOpen(windowIsKey: true), "key again: the same sheet can be opened")
    }

    func testNothingCanBeOpenedWhenNothingIsPending() {
        let rig = Rig()
        XCTAssertFalse(rig.store.canOpen(windowIsKey: true))
        XCTAssertFalse(rig.store.open(requestId: "req-1", windowIsKey: true))
        XCTAssertTrue(rig.sent.isEmpty)
    }

    func testTheOneSecondRunsFromWhenTheSheetWasShownNotFromAnEarlierRequest() {
        let rig = Rig()
        _ = show(rig, request(requestId: "first"))
        rig.advance(10)
        XCTAssertTrue(rig.store.deny(requestId: "first"))
        _ = rig.store.resolve(EnvTunnelResolved(requestId: "first", outcome: "denied"))
        _ = show(rig, request(requestId: "second"))
        XCTAssertFalse(rig.store.canOpen(windowIsKey: true), "a new sheet gets its own second")
        rig.advance(1)
        XCTAssertTrue(rig.store.canOpen(windowIsKey: true))
    }

    // MARK: Deny and Open answer once

    func testDenyIsAlwaysAllowedEvenAtZeroSecondsAndWithoutAKeyWindow() {
        let rig = Rig()
        _ = show(rig)
        XCTAssertTrue(rig.store.deny(requestId: "req-1"))
        XCTAssertEqual(rig.sent, [.confirmAnswer(requestId: "req-1", approve: false)])
    }

    func testOpenThenDenySendsOnlyTheOpen() {
        let rig = Rig()
        _ = show(rig)
        rig.advance(2)
        XCTAssertTrue(rig.store.open(requestId: "req-1", windowIsKey: true))
        XCTAssertFalse(rig.store.deny(requestId: "req-1"), "closing the sheet after Open must not take it back")
        XCTAssertEqual(rig.sent, [.confirmAnswer(requestId: "req-1", approve: true)])
    }

    func testDenyThenOpenSendsOnlyTheDeny() {
        let rig = Rig()
        _ = show(rig)
        rig.advance(2)
        XCTAssertTrue(rig.store.deny(requestId: "req-1"))
        XCTAssertFalse(rig.store.open(requestId: "req-1", windowIsKey: true))
        XCTAssertEqual(rig.sent, [.confirmAnswer(requestId: "req-1", approve: false)])
    }

    func testASecondOpenSendsNothing() {
        let rig = Rig()
        _ = show(rig)
        rig.advance(2)
        XCTAssertTrue(rig.store.open(requestId: "req-1", windowIsKey: true))
        XCTAssertFalse(rig.store.open(requestId: "req-1", windowIsKey: true))
        XCTAssertEqual(rig.answers().count, 1)
    }

    func testASecondDenySendsNothing() {
        let rig = Rig()
        _ = show(rig)
        XCTAssertTrue(rig.store.deny(requestId: "req-1"))
        XCTAssertFalse(rig.store.deny(requestId: "req-1"))
        XCTAssertEqual(rig.answers().count, 1, "Escape then Return, or close then Deny, is one answer")
    }

    func testOpeningForAnotherRequestIdSendsNothing() {
        let rig = Rig()
        _ = show(rig)
        rig.advance(2)
        XCTAssertFalse(rig.store.open(requestId: "some-other-request", windowIsKey: true))
        XCTAssertTrue(rig.sent.isEmpty)
        XCTAssertEqual(rig.store.pendingRequestId, "req-1")
        XCTAssertTrue(rig.store.open(requestId: "req-1", windowIsKey: true), "the real one is still openable")
    }

    // MARK: G3-4: a request this app cannot show truthfully is denied, never approved

    func testAnUnknownClassIsAnsweredDenyOnceAndNeverApproved() {
        let rig = Rig()
        let presentation = rig.store.present(.request(request(envClass: "qa")), focusName: noFocus)
        XCTAssertEqual(presentation, .refused)
        XCTAssertEqual(rig.sent, [.confirmAnswer(requestId: "req-1", approve: false)])
        XCTAssertNil(rig.store.pendingRequestId)
    }

    func testAnUnknownAccessIsAnsweredDenyOnceAndNeverApproved() {
        let rig = Rig()
        XCTAssertEqual(rig.store.present(.request(request(access: "admin")), focusName: noFocus), .refused)
        XCTAssertEqual(rig.sent, [.confirmAnswer(requestId: "req-1", approve: false)])
        XCTAssertNil(rig.store.pendingRequestId)
    }

    func testAZeroOrNegativeTtlIsAnsweredDenyOnceAndNeverApproved() {
        for ttl in [0, -1] {
            let rig = Rig()
            XCTAssertEqual(rig.store.present(.request(request(ttl: ttl)), focusName: noFocus), .refused, "ttl \(ttl)")
            XCTAssertEqual(rig.sent, [.confirmAnswer(requestId: "req-1", approve: false)], "ttl \(ttl)")
            XCTAssertNil(rig.store.pendingRequestId)
        }
    }

    func testAMalformedFrameIsAnsweredDenyOnceAndNeverApproved() {
        let rig = Rig()
        XCTAssertEqual(rig.store.present(.malformed(requestId: "broken-1"), focusName: noFocus), .refused)
        XCTAssertEqual(rig.sent, [.confirmAnswer(requestId: "broken-1", approve: false)])
        XCTAssertNil(rig.store.pendingRequestId)
    }

    func testARefusedRequestCannotBeOpenedLater() {
        let rig = Rig()
        _ = rig.store.present(.request(request(envClass: "qa")), focusName: noFocus)
        rig.advance(5)
        XCTAssertFalse(rig.store.open(requestId: "req-1", windowIsKey: true))
        XCTAssertFalse(rig.store.canOpen(windowIsKey: true))
        XCTAssertTrue(rig.answers().allSatisfy { !$0.approve }, "no approval ever left: \(rig.sent)")
        XCTAssertEqual(rig.answers().count, 1)
    }

    func testASecondRequestWhileOneIsPendingIsDeniedAndTheFirstStaysOpenable() {
        let rig = Rig()
        _ = show(rig, request(requestId: "first"))
        rig.advance(0.5)
        let second = rig.store.present(.request(request(envClass: "staging", requestId: "second")), focusName: noFocus)
        XCTAssertEqual(second, .refused)
        XCTAssertEqual(rig.sent, [.confirmAnswer(requestId: "second", approve: false)])
        XCTAssertEqual(rig.store.pendingRequestId, "first", "a newer request replaces nothing")

        rig.advance(0.5)
        XCTAssertTrue(rig.store.open(requestId: "first", windowIsKey: true),
                      "the first sheet kept its own one-second clock")
        XCTAssertEqual(rig.sent, [.confirmAnswer(requestId: "second", approve: false),
                                  .confirmAnswer(requestId: "first", approve: true)])
    }

    // MARK: Resolved

    func testTheDaemonsResolvedFrameClosesTheRequestAndGivesItsBanner() {
        let cases: [(String, EnvAccessBanner?)] = [
            ("approved", EnvAccessBanner(message: "Production database connection approved for 15 minutes", severity: .info)),
            ("denied", EnvAccessBanner(message: "Production database connection denied", severity: .info)),
            ("timed_out", EnvAccessBanner(message: "Production database connection timed out (no answer in 2 minutes)",
                                          severity: .warning)),
            ("operator_gone", nil),
            ("requester_gone", nil),
            ("something_new", nil),
        ]
        for (outcome, banner) in cases {
            let rig = Rig()
            _ = show(rig)
            XCTAssertEqual(rig.store.resolve(EnvTunnelResolved(requestId: "req-1", outcome: outcome)), banner, outcome)
            XCTAssertNil(rig.store.pendingRequestId, "\(outcome) closes the request")
            XCTAssertFalse(rig.store.canOpen(windowIsKey: true), outcome)
        }
    }

    func testAStagingRequestResolvesToAStagingBanner() {
        let rig = Rig()
        _ = show(rig, request(envClass: "staging", access: "write", ttl: 1800))
        XCTAssertEqual(rig.store.resolve(EnvTunnelResolved(requestId: "req-1", outcome: "approved")),
                       EnvAccessBanner(message: "Staging database connection approved for 30 minutes", severity: .info))
    }

    func testResolvingARequestTheStoreNeverKnewGivesNoBannerAndDisturbsNothing() {
        let rig = Rig()
        _ = show(rig, request(requestId: "mine"))
        XCTAssertNil(rig.store.resolve(EnvTunnelResolved(requestId: "someone-elses", outcome: "approved")))
        XCTAssertEqual(rig.store.pendingRequestId, "mine")
    }

    func testARequestTheStoreRefusedWithoutShowingHasNoBannerWhenTheDaemonResolvesIt() {
        let rig = Rig()
        _ = rig.store.present(.request(request(envClass: "qa", requestId: "refused-1")), focusName: noFocus)
        XCTAssertNil(rig.store.resolve(EnvTunnelResolved(requestId: "refused-1", outcome: "denied")))
    }

    func testARefusedSecondRequestResolvingLeavesTheFirstPending() {
        let rig = Rig()
        _ = show(rig, request(requestId: "first"))
        _ = rig.store.present(.request(request(requestId: "second")), focusName: noFocus)
        XCTAssertNil(rig.store.resolve(EnvTunnelResolved(requestId: "second", outcome: "denied")))
        XCTAssertEqual(rig.store.pendingRequestId, "first")
    }

    func testAnAnsweredRequestStillGetsItsBannerWhenTheDaemonResolvesIt() {
        let opened = Rig()
        _ = show(opened)
        opened.advance(2)
        XCTAssertTrue(opened.store.open(requestId: "req-1", windowIsKey: true))
        XCTAssertEqual(opened.store.resolve(EnvTunnelResolved(requestId: "req-1", outcome: "approved"))?.message,
                       "Production database connection approved for 15 minutes")

        let denied = Rig()
        _ = show(denied)
        XCTAssertTrue(denied.store.deny(requestId: "req-1"))
        XCTAssertEqual(denied.store.resolve(EnvTunnelResolved(requestId: "req-1", outcome: "denied"))?.message,
                       "Production database connection denied")
    }

    func testResolvingTheSameRequestTwiceGivesTheBannerOnce() {
        let rig = Rig()
        _ = show(rig)
        XCTAssertNotNil(rig.store.resolve(EnvTunnelResolved(requestId: "req-1", outcome: "denied")))
        XCTAssertNil(rig.store.resolve(EnvTunnelResolved(requestId: "req-1", outcome: "denied")))
    }

    func testANewRequestCanBeShownOnceTheLastOneIsResolved() {
        let rig = Rig()
        _ = show(rig, request(requestId: "first"))
        _ = rig.store.resolve(EnvTunnelResolved(requestId: "first", outcome: "timed_out"))
        XCTAssertNotNil(show(rig, request(requestId: "second")))
        XCTAssertEqual(rig.store.pendingRequestId, "second")
        XCTAssertTrue(rig.sent.isEmpty)
    }

    func testALostConnectionForgetsThePendingRequestWithoutAnsweringIt() {
        let rig = Rig()
        _ = show(rig, request(requestId: "first"))
        rig.store.connectionLost()
        XCTAssertNil(rig.store.pendingRequestId)
        XCTAssertTrue(rig.sent.isEmpty, "the daemon forgot the request with the connection")
        XCTAssertFalse(rig.store.deny(requestId: "first"))
        XCTAssertNotNil(show(rig, request(requestId: "second")), "a request after a reconnect is shown, not refused")
    }

    // MARK: Policy sheet

    func testAFreshStoreDoesNotKnowThePolicyState() {
        let rig = Rig()
        XCTAssertNil(rig.store.policyState)
        XCTAssertNil(rig.store.preview)
        XCTAssertNil(rig.store.policyResult)
        XCTAssertEqual(rig.store.policyStatusLine, "Environment policy status unknown. Choose Check for Changes…")
    }

    func testCheckForChangesAsksTheDaemonForAPreviewAndClearsTheLastResult() {
        let rig = Rig()
        rig.store.receive(policyState: policyState("rejected", reason: "parse_error", refused: "preview_stale"))
        XCTAssertNotNil(rig.store.policyResult)
        rig.store.checkForChanges()
        XCTAssertEqual(rig.sent, [.policyReloadPreview])
        XCTAssertNil(rig.store.policyResult)
    }

    func testReceivingAPreviewHoldsItAndClearsTheLastResult() {
        let rig = Rig()
        rig.store.receive(policyState: policyState("loaded", refused: "preview_expired"))
        XCTAssertNotNil(rig.store.policyResult)
        rig.store.receive(preview: preview())
        XCTAssertEqual(rig.store.preview, preview())
        XCTAssertNil(rig.store.policyResult)
    }

    func testLoadWithoutAPreviewSendsNothing() {
        let rig = Rig()
        XCTAssertFalse(rig.store.load())
        XCTAssertTrue(rig.sent.isEmpty)
    }

    func testLoadConfirmsThePreviewByItsIdAndKeepsItUntilTheStateReplies() {
        let rig = Rig()
        rig.store.receive(preview: preview(id: "preview-7"))
        XCTAssertTrue(rig.store.load())
        XCTAssertEqual(rig.sent, [.policyReloadConfirm(previewId: "preview-7")])
        XCTAssertEqual(rig.store.preview, preview(id: "preview-7"), "kept until the daemon answers")
    }

    func testKeepCurrentDropsThePreviewAndSendsNothing() {
        let rig = Rig()
        rig.store.receive(preview: preview())
        rig.store.keepCurrent()
        XCTAssertNil(rig.store.preview)
        XCTAssertTrue(rig.sent.isEmpty)
        XCTAssertFalse(rig.store.load(), "there is nothing left to load")
        XCTAssertTrue(rig.sent.isEmpty)
    }

    func testASuccessfulLoadReportsTheCountsFromThePreviewItConfirmed() {
        let rig = Rig()
        rig.store.receive(preview: preview(tunnels: 3, launchers: 2))
        XCTAssertTrue(rig.store.load())
        rig.store.receive(policyState: policyState("loaded"))
        XCTAssertEqual(rig.store.policyState, policyState("loaded"))
        XCTAssertEqual(rig.store.policyStatusLine, "Environment policy loaded: 3 tunnels, 2 launchers")
        XCTAssertEqual(rig.store.policyResult, "Environment policy loaded: 3 tunnels, 2 launchers")
        XCTAssertNil(rig.store.preview, "the preview is spent")
    }

    func testASuccessfulLoadOfOneTunnelAndOneLauncherUsesTheSingular() {
        let rig = Rig()
        rig.store.receive(preview: preview(tunnels: 1, launchers: 1))
        _ = rig.store.load()
        rig.store.receive(policyState: policyState("loaded"))
        XCTAssertEqual(rig.store.policyStatusLine, "Environment policy loaded: 1 tunnel, 1 launcher")
    }

    func testALoadedStateWithNoPreviewHeldHasNoCounts() {
        let rig = Rig()
        rig.store.receive(policyState: policyState("loaded"))
        XCTAssertEqual(rig.store.policyStatusLine, "Environment policy loaded")
        XCTAssertEqual(rig.store.policyResult, "Environment policy loaded")
    }

    func testAnUnsuccessfulStateWithNoRefusalReportsTheNewStateLine() {
        let rig = Rig()
        rig.store.receive(preview: preview())
        _ = rig.store.load()
        rig.store.receive(policyState: policyState("absent"))
        XCTAssertEqual(rig.store.policyStatusLine, "Environment policy not loaded: no policy file is installed")
        XCTAssertEqual(rig.store.policyResult, "Environment policy not loaded: no policy file is installed")
        XCTAssertNil(rig.store.preview)
    }

    func testAStalePreviewSaysTheFileChangedAndStillShowsTheStateTheDaemonHolds() throws {
        let rig = Rig()
        rig.store.receive(preview: preview())
        _ = rig.store.load()
        let state = try JSONDecoder().decode(EnvPolicyState.self, from: try fixtureData("server-env-policy-state.json"))
        rig.store.receive(policyState: state)
        XCTAssertEqual(rig.store.policyStatusLine, "Environment policy not loaded: the policy file is not valid TOML")
        XCTAssertEqual(rig.store.policyResult, "The file changed since this preview. Check again.")
        XCTAssertNil(rig.store.preview)
    }

    func testAnUnknownOrExpiredPreviewSaysItIsNoLongerValid() {
        for refused in ["preview_unknown", "preview_expired"] {
            let rig = Rig()
            rig.store.receive(preview: preview())
            _ = rig.store.load()
            rig.store.receive(policyState: policyState("loaded", refused: refused))
            XCTAssertEqual(rig.store.policyResult, "That preview is no longer valid. Check again.", refused)
            XCTAssertNil(rig.store.preview, refused)
            XCTAssertEqual(rig.store.policyState?.state, "loaded", refused)
        }
    }

    func testAnyOtherRefusalSaysThePolicyWasNotChanged() {
        let rig = Rig()
        rig.store.receive(preview: preview())
        _ = rig.store.load()
        rig.store.receive(policyState: policyState("loaded", refused: "a_refusal_from_the_future"))
        XCTAssertEqual(rig.store.policyResult, "The policy was not changed. Check again.")
        XCTAssertNil(rig.store.preview)
    }

    func testARefusedReplyDoesNotClaimCountsFromThePreviewItRefused() {
        let rig = Rig()
        rig.store.receive(preview: preview(tunnels: 9, launchers: 9))
        _ = rig.store.load()
        rig.store.receive(policyState: policyState("loaded", refused: "preview_stale"))
        XCTAssertFalse(rig.store.policyStatusLine.contains("9"), rig.store.policyStatusLine)
    }

    private func fixtureData(_ name: String, file: StaticString = #filePath) throws -> Data {
        var url = URL(fileURLWithPath: "\(file)")
        for _ in 0..<3 { url.deleteLastPathComponent() }
        return try Data(contentsOf: url.appendingPathComponent("tests/fixtures/env_access/\(name)"))
    }

    // MARK: Watcher notices

    func testAKilledNoticeIsAWarningAndASeenNoticeIsInfo() {
        let rig = Rig()
        let killed = rig.store.record(EnvTunnelNotice(kind: .killed, focusTag: "cody-fixture"), focusName: { _ in "Cody" })
        XCTAssertEqual(killed, EnvAccessBanner(message: "Stopped an AWS session an agent started outside Nostromo (Cody)",
                                               severity: .warning))
        let seen = rig.store.record(EnvTunnelNotice(kind: .seen, focusTag: nil), focusName: noFocus)
        XCTAssertEqual(seen, EnvAccessBanner(message: "An AWS session started outside Nostromo", severity: .info))
    }

    func testRecentNoticesAreNewestFirstAndStampedWithTheClock() {
        let rig = Rig()
        let t0 = rig.clock
        rig.store.record(EnvTunnelNotice(kind: .seen, focusTag: nil), focusName: noFocus)
        rig.advance(30)
        let t1 = rig.clock
        rig.store.record(EnvTunnelNotice(kind: .killed, focusTag: "cody-fixture"), focusName: noFocus)
        XCTAssertEqual(rig.store.recent, [
            EnvAccessRecentEntry(message: "Stopped an AWS session an agent started outside Nostromo (cody-fixture)", at: t1),
            EnvAccessRecentEntry(message: "An AWS session started outside Nostromo", at: t0),
        ])
    }

    func testRecentKeepsOnlyTheTwentyNewestNotices() {
        let rig = Rig()
        for n in 0..<25 {
            rig.advance(1)
            rig.store.record(EnvTunnelNotice(kind: .killed, focusTag: "tag-\(n)"), focusName: noFocus)
        }
        XCTAssertEqual(rig.store.recent.count, 20)
        XCTAssertTrue(rig.store.recent.first?.message.contains("(tag-24)") ?? false, "newest first")
        XCTAssertTrue(rig.store.recent.last?.message.contains("(tag-5)") ?? false, "the five oldest were dropped")
        XCTAssertEqual(rig.store.recent.map(\.at), rig.store.recent.map(\.at).sorted(by: >), "newest to oldest")
    }

    func testRecordingANoticeSendsNothingAndTouchesNoRequest() {
        let rig = Rig()
        _ = show(rig)
        rig.store.record(EnvTunnelNotice(kind: .killed, focusTag: nil), focusName: noFocus)
        XCTAssertTrue(rig.sent.isEmpty)
        XCTAssertEqual(rig.store.pendingRequestId, "req-1")
    }
}

// MARK: - Review fixes: the delay restarts, Load acts on what was shown, nothing survives a reconnect

final class EnvAccessReviewFixTests: XCTestCase {

    private final class Rig {
        var clock = Date(timeIntervalSince1970: 1_800_000_000)
        var sent: [EnvAccessClientMessage] = []
        private(set) var store: EnvAccessStore!
        init() {
            store = EnvAccessStore(transport: { [unowned self] in self.sent.append($0) }, now: { [unowned self] in self.clock })
        }
        func advance(_ seconds: TimeInterval) { clock = clock.addingTimeInterval(seconds) }
    }

    // MARK: Open's delay starts over each time the window becomes key

    func testTheDelayStartsOverWhenTheWindowBecomesKeyAgain() {
        let rig = Rig()
        _ = rig.store.present(.request(request()), focusName: noFocus)
        rig.advance(5)
        XCTAssertTrue(rig.store.canOpen(windowIsKey: true), "up for five seconds, key all along")
        // The person was in another app and comes back: the first click only brings the window forward.
        rig.store.windowBecameKey()
        XCTAssertFalse(rig.store.canOpen(windowIsKey: true))
        XCTAssertFalse(rig.store.open(requestId: "req-1", windowIsKey: true))
        rig.advance(0.999)
        XCTAssertFalse(rig.store.canOpen(windowIsKey: true))
        rig.advance(0.001)
        XCTAssertTrue(rig.store.canOpen(windowIsKey: true))
        XCTAssertTrue(rig.store.open(requestId: "req-1", windowIsKey: true))
        XCTAssertEqual(rig.sent, [.confirmAnswer(requestId: "req-1", approve: true)])
    }

    func testAWindowThatBecameKeyWithNoRequestChangesNothing() {
        let rig = Rig()
        rig.store.windowBecameKey()
        _ = rig.store.present(.request(request()), focusName: noFocus)
        rig.advance(1)
        XCTAssertTrue(rig.store.canOpen(windowIsKey: true), "a key notice before the request does not delay it")
    }

    func testANewRequestForgetsAnEarlierKeyTime() {
        let rig = Rig()
        _ = rig.store.present(.request(request(requestId: "a")), focusName: noFocus)
        rig.advance(1)
        rig.store.windowBecameKey()
        _ = rig.store.deny(requestId: "a")
        rig.advance(10)
        _ = rig.store.present(.request(request(requestId: "b")), focusName: noFocus)
        rig.advance(1)
        XCTAssertTrue(rig.store.canOpen(windowIsKey: true))
    }

    // MARK: Load acts on the preview the person was shown, once

    func testLoadForAPreviewTheStoreNoLongerHoldsSendsNothing() {
        let rig = Rig()
        rig.store.receive(preview: preview(id: "shown"))
        rig.store.receive(preview: preview(id: "newer"))
        XCTAssertFalse(rig.store.load(previewId: "shown"))
        XCTAssertTrue(rig.sent.isEmpty)
        XCTAssertTrue(rig.store.load(previewId: "newer"))
        XCTAssertEqual(rig.sent, [.policyReloadConfirm(previewId: "newer")])
    }

    func testASecondLoadBeforeTheReplyIsNotSent() {
        let rig = Rig()
        rig.store.receive(preview: preview(id: "p1"))
        XCTAssertTrue(rig.store.load(previewId: "p1"))
        XCTAssertTrue(rig.store.isLoading)
        XCTAssertFalse(rig.store.load(previewId: "p1"), "a double click sends one confirm")
        XCTAssertEqual(rig.sent, [.policyReloadConfirm(previewId: "p1")])
        rig.store.receive(policyState: EnvPolicyState(state: "loaded", reason: nil, refused: nil))
        XCTAssertFalse(rig.store.isLoading)
    }

    func testCountsComeFromThePreviewThatWasConfirmed() {
        let rig = Rig()
        rig.store.receive(preview: preview(id: "p1", tunnels: 3, launchers: 2))
        XCTAssertTrue(rig.store.load(previewId: "p1"))
        // Another preview arrives while the confirm is out.
        rig.store.receive(preview: preview(id: "p2", tunnels: 9, launchers: 9))
        rig.store.receive(policyState: EnvPolicyState(state: "loaded", reason: nil, refused: nil))
        XCTAssertEqual(rig.store.policyStatusLine, "Environment policy loaded: 3 tunnels, 2 launchers")
    }

    func testCheckingForChangesDropsTheOldPreviewSoLoadCannotActOnIt() {
        let rig = Rig()
        rig.store.receive(preview: preview(id: "old"))
        rig.store.checkForChanges()
        XCTAssertNil(rig.store.preview)
        XCTAssertFalse(rig.store.load())
        XCTAssertEqual(rig.sent, [.policyReloadPreview])
    }

    func testAPreviewOfAFileThatCannotBeLoadedSaysLoadingTurnsEveryTunnelOff() {
        XCTAssertNil(EnvAccessWording.previewLoadWarning(preview(state: "loaded")))
        let absent = EnvAccessWording.previewLoadWarning(preview(state: "absent"))
        let rejected = EnvAccessWording.previewLoadWarning(preview(state: "rejected", reason: "parse_error"))
        XCTAssertEqual(absent, "Loading this turns every database tunnel off until a valid policy is loaded.")
        XCTAssertEqual(rejected, absent)
    }

    // MARK: A reconnect forgets what the old daemon said

    func testALostConnectionClearsThePolicySheet() {
        let rig = Rig()
        rig.store.receive(preview: preview(id: "p1", tunnels: 3, launchers: 2))
        _ = rig.store.load(previewId: "p1")
        rig.store.receive(policyState: EnvPolicyState(state: "loaded", reason: nil, refused: nil))
        rig.store.receive(preview: preview(id: "p2"))
        rig.store.connectionLost()
        XCTAssertNil(rig.store.policyState)
        XCTAssertNil(rig.store.preview)
        XCTAssertNil(rig.store.policyResult)
        XCTAssertFalse(rig.store.isLoading)
        XCTAssertEqual(rig.store.policyStatusLine, "Environment policy status unknown. Choose Check for Changes…")
    }

    // MARK: Plain text

    func testLineSeparatorsAndZeroWidthCharactersAreRemovedSoALabelCannotImitateARow() {
        let hostile = "portal\u{2028}Access: Read-only\u{200B}\u{FEFF}\u{2029}x\u{061C}"
        let text = EnvAccessWording.plainText(hostile)
        XCTAssertEqual(text, "portalAccess: Read-onlyx")
        let model = EnvAccessWording.sheetModel(for: request(hostClass: hostile), focusName: noFocus)
        XCTAssertEqual(model?.rows.first { $0.label == "Database" }?.value, "portalAccess: Read-onlyx")
    }
}

// MARK: - The AppKit sheets, by their source (as `TerminalFitnessTests` does for the remote-shell sheet)

/// What the sheets must do cannot be driven without a window server, so these read the code that does it.
final class EnvAccessSheetFitnessTests: XCTestCase {

    private func app(_ path: String, file: StaticString = #filePath) throws -> String {
        var url = URL(fileURLWithPath: "\(file)")
        for _ in 0..<3 { url.deleteLastPathComponent() }
        let source = try String(contentsOf: url.appendingPathComponent("macOS/Nostromo/\(path)"), encoding: .utf8)
        // Code only: comment lines (which may name the very thing being forbidden) are dropped.
        return source.components(separatedBy: "\n")
            .filter { !$0.trimmingCharacters(in: .whitespaces).hasPrefix("//") }
            .joined(separator: "\n")
    }

    /// The presenter and the sheet it builds (two files: the sheet also compiles into the test target).
    private func sheet() throws -> String {
        try app("UI/EnvAccess/TunnelConfirmPresenter.swift") + "\n" + app("UI/EnvAccess/EnvTunnelConfirmSheet.swift")
    }

    /// The policy sheet's window and its SwiftUI view.
    private func policySheet() throws -> String {
        try app("UI/EnvAccess/EnvPolicySheet.swift") + "\n" + app("UI/EnvAccess/EnvPolicyView.swift")
    }

    private func body(of function: String, in code: String) throws -> String {
        let start = try XCTUnwrap(code.range(of: function), "\(function) not found")
        let rest = code[start.upperBound...]
        let end = rest.range(of: "\n    }\n")?.lowerBound ?? rest.endIndex
        return String(rest[..<end])
    }

    func testDenyIsTheDefaultButtonAndTheKeyboardFocusWhenTheSheetAppears() throws {
        let code = try sheet()
        XCTAssertTrue(code.contains(#"denyButton.keyEquivalent = "\r""#), "Return must trigger Deny")
        XCTAssertTrue(code.contains("win.initialFirstResponder = denyButton"), "Deny, not Open, holds the focus first")
        XCTAssertFalse(code.contains("initialFirstResponder = openButton"))
        XCTAssertFalse(code.contains("openButton.keyEquivalent"), "Open never has a key equivalent")
        XCTAssertNotNil(code.range(of: #"(?s)final class DenyButton:\s*NSButton.*?canBecomeKeyView:\s*Bool\s*\{\s*true"#,
                                   options: .regularExpression))
    }

    func testEscapeAndClosingTheWindowAreDenials() throws {
        let code = try sheet()
        XCTAssertTrue(code.contains("override func cancelOperation"), "Escape lands in cancelOperation")
        XCTAssertTrue(code.contains("win.onCancel = { [weak self] in self?.denyTapped(nil) }"))
        XCTAssertTrue(code.contains(#"escapeButton.keyEquivalent = "\u{1b}""#))
        let closing = try body(of: "func windowWillClose(_ notification: Notification) {", in: code)
        XCTAssertTrue(closing.contains("finish(approve: false)"), "closing the sheet is a Deny:\n\(closing)")
    }

    func testOpenAsksTheEnvAccessGestureBeforeItCanApprove() throws {
        let code = try sheet()
        let tapped = try body(of: "@objc private func openTapped(_ sender: NSButton) {", in: code)
        XCTAssertTrue(tapped.contains("EnvAccessGesture.permitsOpen(event: NSApp.currentEvent, control: sender)"), tapped)
        XCTAssertFalse(tapped.contains("TerminalInputGuard"), "the terminal's guard lets a QA build's synthetic input through")
        let guardAt = try XCTUnwrap(tapped.range(of: "permitsOpen")?.lowerBound)
        let approveAt = try XCTUnwrap(tapped.range(of: "finish(approve: true)")?.lowerBound)
        XCTAssertLessThan(guardAt, approveAt, "the gesture check comes before the approval")
    }

    func testTheGestureChecksNeverAllowSyntheticInputAndOpenRefusesAKey() throws {
        let code = try sheet()
        let gate = try XCTUnwrap(code.range(of: "enum EnvAccessGesture {"), "EnvAccessGesture is in the confirm sheet's file")
        let rest = String(code[gate.upperBound...])
        let open = try XCTUnwrap(rest.range(of: "static func permitsOpen("))
        let load = try XCTUnwrap(rest.range(of: "static func permitsLoad("))
        let openBody = String(rest[open.lowerBound..<(open.lowerBound < load.lowerBound ? load.lowerBound : rest.endIndex)])
        let loadBody = String(rest[load.lowerBound..<(load.lowerBound < open.lowerBound ? open.lowerBound : rest.endIndex)])
        XCTAssertTrue(openBody.contains("allowsSynthetic: { false }"), openBody)
        XCTAssertTrue(loadBody.contains("allowsSynthetic: { false }"), loadBody)
        XCTAssertTrue(openBody.contains(".keyDown"), "Open is mouse-only:\n\(openBody)")
        XCTAssertTrue(loadBody.contains("contentView"), "Load's control is its window's content view:\n\(loadBody)")
    }

    func testOpenCanNeverBecomeAKeyViewOrTheFirstResponder() throws {
        let code = try sheet()
        let open = try XCTUnwrap(code.range(of: #"class OpenButton:\s*NSButton\s*\{"#, options: .regularExpression),
                                 "OpenButton not found")
        let cls = String(code[open.upperBound...].prefix(400))
        XCTAssertNotNil(cls.range(of: #"canBecomeKeyView:\s*Bool\s*\{\s*false\s*\}"#, options: .regularExpression), cls)
        XCTAssertNotNil(cls.range(of: #"acceptsFirstResponder:\s*Bool\s*\{\s*false\s*\}"#, options: .regularExpression), cls)
        XCTAssertTrue(code.contains("openButton.refusesFirstResponder = true"))
    }

    func testTheRowValuesAreSingleLineTruncatingFieldsAndAskedByHasItsOwnStyle() throws {
        let code = try sheet()
        XCTAssertTrue(code.contains("maximumNumberOfLines = 1"), "a row value is one line")
        XCTAssertTrue(code.contains(".byTruncatingTail"), "a long value ends in an ellipsis")
        XCTAssertTrue(code.contains("usesSingleLineMode = true"))
        XCTAssertFalse(code.contains(".byWordWrapping"), "no row wraps onto a line that could pass for another row")
        XCTAssertTrue(code.contains(#"setAccessibilityIdentifier("env-tunnel-asked-by")"#),
                      "the Asked by value is styled apart from the other rows")
    }

    func testApprovingGoesThroughTheStoresDelayAndKeyWindowCheck() throws {
        let code = try sheet()
        let finish = try body(of: "private func finish(approve: Bool) {", in: code)
        XCTAssertTrue(finish.contains("store.open(requestId: requestId, windowIsKey: window?.isKeyWindow ?? false)"), finish)
        XCTAssertTrue(finish.contains("else { return }"), "a refused Open leaves the sheet up:\n\(finish)")
    }

    func testTheWindowBecomingKeyRestartsTheDelayAndOpenStartsOff() throws {
        let code = try sheet()
        XCTAssertTrue(code.contains("openButton.isEnabled = false"))
        XCTAssertTrue(code.contains("NSWindow.didBecomeKeyNotification"))
        XCTAssertTrue(code.contains("store.windowBecameKey()"))
        XCTAssertTrue(code.contains("store.canOpen(windowIsKey: window?.isKeyWindow ?? false)"))
    }

    func testNoWindowToShowTheSheetInIsADeny() throws {
        let code = try sheet()
        let present = try body(of: "private func present(_ frame: EnvTunnelConfirmFrame) {", in: code)
        let noHost = try XCTUnwrap(present.range(of: "guard let host = RemoteShellPresenter.hostWindow() else {"))
        XCTAssertTrue(present[noHost.upperBound...].prefix(200).contains("store.deny(requestId: requestId)"), present)
    }

    func testAResolvedFrameClosesTheSheetWithoutAnswering() throws {
        let code = try sheet()
        let closing = try body(of: "func closeWithoutAnswering() {", in: code)
        XCTAssertTrue(closing.contains("resolved = true"))
        XCTAssertFalse(closing.contains("store."), "closing for the daemon's resolution sends nothing:\n\(closing)")
    }

    func testOnlyTheSheetAndTheStoreEverApprove() throws {
        var urls: [String] = []
        let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("Nostromo")
        let walker = FileManager.default.enumerator(at: root, includingPropertiesForKeys: nil)
        while let url = walker?.nextObject() as? URL {
            guard url.pathExtension == "swift" else { continue }
            let code = try String(contentsOf: url, encoding: .utf8)
            if code.contains("approve: true") || code.contains(".open(requestId:") { urls.append(url.lastPathComponent) }
        }
        XCTAssertEqual(Set(urls), ["EnvAccessStore.swift", "EnvTunnelConfirmSheet.swift"],
                       "only the store sends an approval, and only the confirm sheet asks it to")
    }

    func testLoadNeedsAHumanGestureAndActsOnTheDrawnPreview() throws {
        let code = try policySheet()
        let load = try XCTUnwrap(code.range(of: #"Button("Load") {"#))
        let tail = String(code[load.upperBound...].prefix(300))
        let gestureAt = try XCTUnwrap(tail.range(of: "gesture()")?.lowerBound, tail)
        let loadAt = try XCTUnwrap(tail.range(of: "model.load(previewId: preview.previewId)")?.lowerBound, tail)
        XCTAssertLessThan(gestureAt, loadAt, "the gesture is asked before anything is loaded:\n\(tail)")
        XCTAssertTrue(code.contains("EnvAccessGesture.permitsLoad("), "the sheet's gesture is the env-access one")
        XCTAssertFalse(code.contains("HumanGesture.permit"), "no direct HumanGesture call that could allow synthetic input")
        XCTAssertFalse(code.contains("DeviceWindowGesture"))
        XCTAssertTrue(code.contains(#"Button("Keep Current") { model.keepCurrent() }.keyboardShortcut(.defaultAction)"#),
                      "Keep Current, not Load, is the default button")
    }

    /// Backstop for `EnvPolicySheetLayoutTests` (which measures the buttons): the preview list scrolls and
    /// Load and Keep Current are not inside what scrolls.
    func testThePreviewListScrollsAndLoadAndKeepCurrentAreOutsideIt() throws {
        let code = try policySheet()
        let start = try XCTUnwrap(code.range(of: "ScrollView {"), "the policy sheet scrolls its lists")
        var depth = 1
        var end = start.upperBound
        while end < code.endIndex, depth > 0 {
            if code[end] == "{" { depth += 1 } else if code[end] == "}" { depth -= 1 }
            end = code.index(after: end)
        }
        let scrolled = String(code[start.upperBound..<end])
        XCTAssertTrue(scrolled.contains("previewList"), "the preview list is what scrolls:\n\(scrolled)")
        XCTAssertFalse(scrolled.contains(#"Button("Load")"#), "Load must not scroll away")
        XCTAssertFalse(scrolled.contains(#"Button("Keep Current")"#), "Keep Current must not scroll away")
        XCTAssertTrue(code.contains(#"Button("Load")"#) && code.contains(#"Button("Keep Current")"#))
        let list = try body(of: "private func previewList(", in: code)
        XCTAssertFalse(list.contains("Button("), "no button inside the list that scrolls")
    }
}

// MARK: - The reload preview says what changed

private func markedTunnel(id: String = "staging-portal-read", envClass: String = "staging", access: String = "read",
                          hostClass: String = "portal database", ttl: Int = 3600, readOnlyDbUser: Bool? = nil,
                          change: String? = nil, changed: [String] = []) -> EnvPolicyPreviewTunnel {
    EnvPolicyPreviewTunnel(id: id, envClass: envClass, access: access, hostClass: hostClass, ttlSecs: ttl,
                           readOnlyDbUser: readOnlyDbUser, change: change, changed: changed)
}

private func markedLauncher(name: String = "staging-db", tunnels: [String] = ["staging-portal-read"],
                            hashChanged: Bool = false, change: String? = nil,
                            changed: [String] = []) -> EnvPolicyPreviewLauncher {
    EnvPolicyPreviewLauncher(name: name, tunnels: tunnels, hashChanged: hashChanged, change: change, changed: changed)
}

final class EnvAccessChangeWordingTests: XCTestCase {

    private let unknown = "something this app does not know"

    // MARK: Aspect words

    func testEveryTunnelAspectHasItsOwnPlainWords() {
        let expected: [(String, String)] = [
            ("class", "environment"), ("access", "access"), ("read_only_db_user", "read-only user"),
            ("target", "where it connects"), ("ttl", "time limit"),
            ("launcher_set", "which launchers can open it"), ("label", "label"),
        ]
        for (aspect, words) in expected {
            XCTAssertEqual(EnvAccessWording.tunnelAspectWords(aspect), words, aspect)
        }
        for aspect in ["", "future_aspect", "Target", "account_id"] {
            XCTAssertEqual(EnvAccessWording.tunnelAspectWords(aspect), unknown, aspect)
        }
    }

    func testEveryLauncherAspectHasItsOwnPlainWords() {
        XCTAssertEqual(EnvAccessWording.launcherAspectWords("script"), "script")
        XCTAssertEqual(EnvAccessWording.launcherAspectWords("tunnels"), "tunnels it can open")
        for aspect in ["", "path", "sha256", "future_aspect"] {
            XCTAssertEqual(EnvAccessWording.launcherAspectWords(aspect), unknown, aspect)
        }
    }

    // MARK: Change lines

    func testATunnelsChangeLineNamesWhatChangedInTheOrderTheDaemonSentIt() {
        let t = { (change: String?, changed: [String]) in
            EnvAccessWording.previewChangeLine(markedTunnel(change: change, changed: changed))
        }
        XCTAssertEqual(t("added", []), "Added")
        XCTAssertEqual(t("removed", []), "Removed")
        XCTAssertEqual(t("changed", ["target", "read_only_db_user"]), "Changed: where it connects, read-only user")
        XCTAssertEqual(t("changed", ["read_only_db_user"]), "Changed: read-only user")
        XCTAssertEqual(t("changed", ["launcher_set"]), "Changed: which launchers can open it")
        XCTAssertEqual(t("changed", []), "Changed")
        XCTAssertNil(t("unchanged", []))
        XCTAssertNil(t(nil, []))
    }

    func testAChangeWordOrAspectTheAppDoesNotKnowIsShownAsAChangeItCannotName() {
        let t = { (change: String?, changed: [String]) in
            EnvAccessWording.previewChangeLine(markedTunnel(change: change, changed: changed))
        }
        XCTAssertEqual(t("teleported", []), "Changed: something this app does not know")
        XCTAssertEqual(t("changed", ["target", "future_aspect"]), "Changed: where it connects, something this app does not know")
    }

    func testALaunchersChangeLineNamesWhatChanged() {
        let l = { (change: String?, changed: [String]) in
            EnvAccessWording.previewChangeLine(markedLauncher(change: change, changed: changed))
        }
        XCTAssertEqual(l("added", []), "Added")
        XCTAssertEqual(l("removed", []), "Removed")
        XCTAssertEqual(l("changed", ["tunnels"]), "Changed: tunnels it can open")
        XCTAssertEqual(l("changed", ["script", "tunnels"]), "Changed: script, tunnels it can open")
        XCTAssertEqual(l("changed", []), "Changed")
        XCTAssertNil(l("unchanged", []))
        XCTAssertNil(l(nil, []))
        XCTAssertEqual(l("teleported", []), "Changed: something this app does not know")
    }

    // MARK: Warnings

    private func warnings(_ envClass: String, _ access: String, ro: Bool? = nil, _ changed: [String],
                          change: String? = "changed") -> [String] {
        EnvAccessWording.previewWarnings(markedTunnel(envClass: envClass, access: access, readOnlyDbUser: ro,
                                                      change: change, changed: changed))
    }

    func testRepointingATunnelWarnsInTheWordsOfItsKind() {
        XCTAssertEqual(warnings("production", "read", ro: true, ["target"]),
                       ["This changes where a production tunnel connects."])
        XCTAssertEqual(warnings("staging", "write", ro: false, ["target"]),
                       ["This changes where a staging write tunnel connects."])
        XCTAssertEqual(warnings("staging", "read", ro: true, ["target"]),
                       ["This changes where a staging tunnel connects."])
    }

    func testChangingATunnelsEnvironmentWarnsInTheDirectionItMoved() {
        XCTAssertEqual(warnings("production", "read", ro: true, ["class"]), ["This makes a tunnel production."])
        XCTAssertEqual(warnings("staging", "read", ro: true, ["class"]), ["This changes a production tunnel to staging."])
    }

    func testLettingAStagingTunnelWriteWarns() {
        XCTAssertEqual(warnings("staging", "write", ro: false, ["access"]), ["This lets a staging tunnel write."])
        XCTAssertEqual(warnings("staging", "read", ro: true, ["access"]), [], "narrowing to read is not a warning")
    }

    func testFlippingTheReadOnlyUserWarnsAccordingToWhatItNowMeans() {
        XCTAssertEqual(warnings("staging", "read", ro: true, ["read_only_db_user"]),
                       ["This lets a staging tunnel open without asking."])
        XCTAssertEqual(warnings("staging", "read", ro: false, ["read_only_db_user"]), [],
                       "a read tunnel that now asks each time is the safer way round")
        XCTAssertEqual(warnings("production", "read", ro: true, ["read_only_db_user"]),
                       ["This changes the read-only user of a production tunnel."])
        XCTAssertEqual(warnings("staging", "write", ro: true, ["read_only_db_user"]),
                       ["This changes the read-only user of a staging write tunnel."])
        XCTAssertEqual(warnings("staging", "write", ro: false, ["read_only_db_user"]),
                       ["This changes the read-only user of a staging write tunnel."])
    }

    func testSeveralWarningsComeInAFixedOrderWhateverOrderTheDaemonSentTheAspects() {
        XCTAssertEqual(warnings("production", "read", ro: true, ["read_only_db_user", "class", "target"]),
                       ["This changes where a production tunnel connects.",
                        "This makes a tunnel production.",
                        "This changes the read-only user of a production tunnel."])
    }

    func testChangesThatLoosenNothingHaveNoWarning() {
        for aspect in ["ttl", "label", "launcher_set", "future_aspect"] {
            XCTAssertEqual(warnings("production", "read", ro: true, [aspect]), [], aspect)
        }
    }

    func testOnlyAChangedTunnelCarriesWarnings() {
        let changes: [String?] = ["added", "removed", "unchanged", nil]
        for change in changes {
            XCTAssertEqual(warnings("production", "read", ro: true, ["target", "class"], change: change), [],
                           "\(change ?? "nil")")
        }
    }

    // MARK: Lines

    func testAPreviewTunnelLineSaysWhetherOpeningItAsksWhenTheDaemonSaysWhetherItsUserIsReadOnly() {
        XCTAssertEqual(EnvAccessWording.previewTunnelLine(markedTunnel(readOnlyDbUser: true)),
                       "staging-portal-read · Staging · Read-only · portal database · 60 minutes · opens without asking")
        XCTAssertEqual(EnvAccessWording.previewTunnelLine(markedTunnel(readOnlyDbUser: false)),
                       "staging-portal-read · Staging · Read-only · portal database · 60 minutes · asks each time")
        XCTAssertEqual(EnvAccessWording.previewTunnelLine(markedTunnel(id: "w", access: "write", ttl: 1800, readOnlyDbUser: true)),
                       "w · Staging · Read and write · portal database · 30 minutes · asks each time",
                       "a write tunnel always asks")
        XCTAssertEqual(EnvAccessWording.previewTunnelLine(
            markedTunnel(id: "p", envClass: "production", ttl: 900, readOnlyDbUser: true)),
                       "p · Production · Read-only · portal database · 15 minutes · asks each time",
                       "a production tunnel always asks")
    }

    func testAPreviewTunnelLineFromADaemonThatDoesNotSayAddsNothingAboutAsking() {
        XCTAssertEqual(EnvAccessWording.previewTunnelLine(markedTunnel(readOnlyDbUser: nil)),
                       "staging-portal-read · Staging · Read-only · portal database · 60 minutes")
    }

    func testAnIdOrLabelWithUnusualCharactersIsMarkedSoItCannotPassForAnother() {
        XCTAssertEqual(EnvAccessWording.unusualCharactersMarker, " (unusual characters)")
        XCTAssertEqual(EnvAccessWording.previewLabel("portal database"), "portal database")
        // A Cyrillic "а" in an otherwise ordinary id, accents, a zero-width space and a tab.
        for raw in ["st\u{0430}ging-portal-read", "port\u{00E9}", "portal\u{200B}database", "portal\tdatabase"] {
            let shown = EnvAccessWording.previewLabel(raw)
            XCTAssertTrue(shown.hasSuffix(EnvAccessWording.unusualCharactersMarker), "\(raw.debugDescription) -> \(shown)")
        }
        XCTAssertEqual(EnvAccessWording.previewLabel("portal\u{200B}database"),
                       "portaldatabase (unusual characters)", "the hidden character is dropped and the label marked")
        let line = EnvAccessWording.previewTunnelLine(markedTunnel(id: "st\u{0430}ging-portal-read", hostClass: "porta\u{200B}l"))
        XCTAssertTrue(line.hasPrefix("st\u{0430}ging-portal-read (unusual characters) · Staging"), line)
        XCTAssertTrue(line.contains("portal (unusual characters) · "), line)
    }

    func testAPreviewLauncherLineListsTheTunnelIdsItCanOpenInTheOrderSent() {
        XCTAssertEqual(EnvAccessWording.previewLauncherLine(markedLauncher(tunnels: ["b", "a", "c"])),
                       "staging-db · can open: b, a, c")
        XCTAssertEqual(EnvAccessWording.previewLauncherLine(markedLauncher(tunnels: ["a"], change: "changed", changed: ["tunnels"])),
                       "staging-db · can open: a")
    }

    func testAScriptChangedSuffixIsOnlyForADaemonThatSendsNoChangeMarks() {
        XCTAssertEqual(EnvAccessWording.previewLauncherLine(markedLauncher(tunnels: ["a"], hashChanged: true)),
                       "staging-db · can open: a · script changed")
        XCTAssertEqual(EnvAccessWording.previewLauncherLine(markedLauncher(tunnels: ["a"], hashChanged: false)),
                       "staging-db · can open: a")
        // A newer daemon says it in the change line (`script`), not twice.
        for change in ["changed", "added", "unchanged"] {
            let line = EnvAccessWording.previewLauncherLine(markedLauncher(tunnels: ["a"], hashChanged: true, change: change))
            XCTAssertFalse(line.contains("script changed"), "\(change): \(line)")
        }
    }

    func testTheWatcherLineSaysWhatTheWatcherWillDo() {
        XCTAssertEqual(EnvAccessWording.watcherLine("enforce"),
                       "Watcher: stops AWS sessions an agent starts outside Nostromo")
        XCTAssertEqual(EnvAccessWording.watcherLine("observe"),
                       "Watcher: only reports AWS sessions started outside Nostromo, never stops them")
        XCTAssertNil(EnvAccessWording.watcherLine(nil))
        XCTAssertEqual(EnvAccessWording.watcherLine("pause"), "Watcher: a setting this app does not know")
    }

    func testEverySettingChangeHasItsOwnLine() {
        XCTAssertEqual(EnvAccessWording.settingChangeLine("watcher"), "Changed: watcher")
        XCTAssertEqual(EnvAccessWording.settingChangeLine("forbidden_roles"), "Changed: forbidden roles")
        XCTAssertEqual(EnvAccessWording.settingChangeLine("ports"), "Changed: local port range")
        XCTAssertEqual(EnvAccessWording.settingChangeLine("future_setting"), "Changed: a setting this app does not know")
    }

    func testOnlyASettingThatLoosensTheWatcherOrMovesTheRoleListWarns() {
        XCTAssertEqual(EnvAccessWording.settingWarning("watcher", watcher: "observe"),
                       "This lets AWS sessions an agent starts outside Nostromo keep running.")
        XCTAssertNil(EnvAccessWording.settingWarning("watcher", watcher: "enforce"), "turning the watcher on is not a warning")
        XCTAssertNil(EnvAccessWording.settingWarning("watcher", watcher: nil))
        XCTAssertEqual(EnvAccessWording.settingWarning("forbidden_roles", watcher: "enforce"),
                       "This changes which roles no tunnel may use.")
        XCTAssertNil(EnvAccessWording.settingWarning("ports", watcher: "observe"))
        XCTAssertNil(EnvAccessWording.settingWarning("future_setting", watcher: "observe"))
    }

    func testTheUnchangedSummaryCountsEntries() {
        XCTAssertEqual(EnvAccessWording.unchangedSummary(1), "Unchanged: 1 entry")
        XCTAssertEqual(EnvAccessWording.unchangedSummary(2), "Unchanged: 2 entries")
        XCTAssertEqual(EnvAccessWording.unchangedSummary(14), "Unchanged: 14 entries")
    }

    func testTheNoticesSayExactlyWhatTheyAreFor() {
        XCTAssertEqual(EnvAccessWording.noChangeMarksNotice,
                       "This daemon can't say what changed. Below is everything in the file, not just the changes.")
        XCTAssertEqual(EnvAccessWording.firstLoadNotice, "No policy is loaded now, so everything below is new.")
    }

    // MARK: Sections

    func testADaemonThatSendsNoChangeMarksGetsTheWholeFileUnderANoticeAndNeverALookOfChanges() {
        let p = EnvPolicyPreview(
            previewId: "p", state: "loaded", reason: nil,
            tunnels: [markedTunnel(id: "t1"), markedTunnel(id: "t2", envClass: "production", ttl: 900)],
            launchers: [markedLauncher(name: "l1", tunnels: ["t1"], hashChanged: true)])
        XCTAssertFalse(p.showsChanges)
        let s = EnvAccessWording.previewSections(p)
        XCTAssertEqual(s.notice, EnvAccessWording.noChangeMarksNotice)
        XCTAssertEqual(s.changed.map(\.line), [
            "t1 · Staging · Read-only · portal database · 60 minutes",
            "t2 · Production · Read-only · portal database · 15 minutes",
            "l1 · can open: t1 · script changed",
        ], "every tunnel, then every launcher")
        XCTAssertTrue(s.changed.allSatisfy { $0.changeLine == nil && $0.warnings.isEmpty })
        XCTAssertEqual(s.changed.map(\.isProduction), [false, true, false])
        XCTAssertEqual(s.removed, [])
        XCTAssertEqual(s.unchanged, [])
        XCTAssertNil(s.watcherLine)
    }

    func testAnOldDaemonsPreviewGetsNoWarningsEvenIfAnEntryCarriesStrayChangeWords() {
        let p = EnvPolicyPreview(
            previewId: "p", state: "loaded", reason: nil,
            tunnels: [markedTunnel(id: "t1", envClass: "production", change: "changed", changed: ["target"])],
            launchers: [])
        let s = EnvAccessWording.previewSections(p)
        XCTAssertEqual(s.notice, EnvAccessWording.noChangeMarksNotice)
        XCTAssertEqual(s.changed.count, 1)
        XCTAssertNil(s.changed[0].changeLine)
        XCTAssertEqual(s.changed[0].warnings, [])
    }

    private func richPreview(current: String? = "loaded", watcher: String? = "observe",
                             settings: [String] = ["watcher"]) -> EnvPolicyPreview {
        EnvPolicyPreview(
            previewId: "p", state: "loaded", reason: nil,
            tunnels: [
                markedTunnel(id: "same", readOnlyDbUser: true, change: "unchanged"),
                markedTunnel(id: "moved", envClass: "production", ttl: 900, readOnlyDbUser: true,
                             change: "changed", changed: ["target"]),
                markedTunnel(id: "fresh", access: "write", ttl: 1800, readOnlyDbUser: false, change: "added"),
            ],
            launchers: [
                markedLauncher(name: "quiet", tunnels: ["same"], change: "unchanged"),
                markedLauncher(name: "granted", tunnels: ["same", "moved"], change: "changed", changed: ["tunnels"]),
            ],
            current: current,
            removedTunnels: [markedTunnel(id: "gone", ttl: 7200, readOnlyDbUser: true, change: "removed")],
            removedLaunchers: [markedLauncher(name: "retired", tunnels: ["gone"], change: "removed")],
            watcher: watcher, settingsChanged: settings)
    }

    func testChangesComeFirstThenRemovalsThenTheUnchangedOnes() {
        let s = EnvAccessWording.previewSections(richPreview())
        XCTAssertNil(s.notice)
        XCTAssertEqual(s.watcherLine, "Watcher: only reports AWS sessions started outside Nostromo, never stops them")

        XCTAssertEqual(s.changed, [
            EnvPolicyPreviewItem(
                line: "moved · Production · Read-only · portal database · 15 minutes · asks each time",
                changeLine: "Changed: where it connects",
                warnings: ["This changes where a production tunnel connects."], isProduction: true),
            EnvPolicyPreviewItem(
                line: "fresh · Staging · Read and write · portal database · 30 minutes · asks each time",
                changeLine: "Added", warnings: [], isProduction: false),
            EnvPolicyPreviewItem(
                line: "granted · can open: same, moved",
                changeLine: "Changed: tunnels it can open", warnings: [], isProduction: false),
            EnvPolicyPreviewItem(
                line: "Changed: watcher", changeLine: nil,
                warnings: ["This lets AWS sessions an agent starts outside Nostromo keep running."], isProduction: false),
        ], "added and changed tunnels, then launchers, then settings")

        XCTAssertEqual(s.removed, [
            EnvPolicyPreviewItem(
                line: "gone · Staging · Read-only · portal database · 120 minutes · opens without asking",
                changeLine: "Removed", warnings: [], isProduction: false),
            EnvPolicyPreviewItem(line: "retired · can open: gone", changeLine: "Removed", warnings: [], isProduction: false),
        ])

        XCTAssertEqual(s.unchanged.map(\.line), [
            "same · Staging · Read-only · portal database · 60 minutes · opens without asking",
            "quiet · can open: same",
        ])
        XCTAssertTrue(s.unchanged.allSatisfy { $0.changeLine == nil && $0.warnings.isEmpty })
    }

    func testEachChangedSettingIsOneItemInThePreviewOrderAndAWatcherTurnedToEnforceDoesNotWarn() {
        let s = EnvAccessWording.previewSections(
            richPreview(watcher: "enforce", settings: ["ports", "watcher", "forbidden_roles"]))
        let settings = s.changed.suffix(3)
        XCTAssertEqual(settings.map(\.line), ["Changed: local port range", "Changed: watcher", "Changed: forbidden roles"])
        XCTAssertEqual(settings.map(\.warnings), [[], [], ["This changes which roles no tunnel may use."]])
        XCTAssertTrue(settings.allSatisfy { $0.changeLine == nil && !$0.isProduction })
    }

    func testAFirstLoadSaysEverythingIsNewWhateverTheCurrentStateWas() {
        for current in ["absent", "rejected"] {
            let p = EnvPolicyPreview(
                previewId: "p", state: "loaded", reason: nil,
                tunnels: [markedTunnel(id: "t1", readOnlyDbUser: true, change: "added"),
                          markedTunnel(id: "t2", envClass: "production", ttl: 900, readOnlyDbUser: true, change: "added")],
                launchers: [markedLauncher(name: "l1", tunnels: ["t1"], change: "added")],
                current: current, watcher: "enforce")
            XCTAssertTrue(p.showsChanges, current)
            let s = EnvAccessWording.previewSections(p)
            XCTAssertEqual(s.notice, EnvAccessWording.firstLoadNotice, current)
            XCTAssertEqual(s.changed.count, 3, current)
            XCTAssertEqual(s.changed.map(\.changeLine), ["Added", "Added", "Added"], current)
            XCTAssertEqual(s.removed, [], current)
            XCTAssertEqual(s.unchanged, [], current)
            XCTAssertEqual(s.watcherLine, "Watcher: stops AWS sessions an agent starts outside Nostromo", current)
        }
    }

    func testARewriteThatChangesNothingShowsNothingAsChangedAndAllEntriesUnderUnchanged() {
        let p = EnvPolicyPreview(
            previewId: "p", state: "loaded", reason: nil,
            tunnels: [markedTunnel(id: "t1", readOnlyDbUser: true, change: "unchanged"),
                      markedTunnel(id: "t2", readOnlyDbUser: false, change: "unchanged")],
            launchers: [markedLauncher(name: "l1", tunnels: ["t1"], change: "unchanged")],
            current: "loaded", watcher: "enforce")
        let s = EnvAccessWording.previewSections(p)
        XCTAssertNil(s.notice)
        XCTAssertEqual(s.changed, [])
        XCTAssertEqual(s.removed, [])
        XCTAssertEqual(s.unchanged.count, 3)
    }

    func testAChangeWordTheAppDoesNotKnowIsNeverHiddenAmongTheUnchanged() {
        let p = EnvPolicyPreview(
            previewId: "p", state: "loaded", reason: nil,
            tunnels: [markedTunnel(id: "odd", readOnlyDbUser: true, change: "teleported")],
            launchers: [], current: "loaded")
        let s = EnvAccessWording.previewSections(p)
        XCTAssertEqual(s.unchanged, [])
        XCTAssertEqual(s.changed.map(\.changeLine), ["Changed: something this app does not know"])
    }

    func testAFileThatCannotBeLoadedListsEverythingTheDaemonHoldsAsRemoved() {
        let p = EnvPolicyPreview(
            previewId: "p", state: "rejected", reason: "parse_error", tunnels: [], launchers: [],
            current: "loaded",
            removedTunnels: [markedTunnel(id: "gone", readOnlyDbUser: true, change: "removed")],
            removedLaunchers: [markedLauncher(name: "retired", tunnels: ["gone"], change: "removed")])
        let s = EnvAccessWording.previewSections(p)
        XCTAssertNil(s.notice)
        XCTAssertEqual(s.changed, [])
        XCTAssertEqual(s.removed.map(\.changeLine), ["Removed", "Removed"])
        XCTAssertNil(s.watcherLine, "no candidate, no watcher")
    }

    func testTheSectionsOfOneEditAreNotAllTheSameAsTheSectionsOfAnother() {
        // The whole point: four edits that used to read identically now read differently.
        let base = markedTunnel(id: "t", readOnlyDbUser: true, change: "unchanged")
        let launcherGranted = EnvPolicyPreview(
            previewId: "p", state: "loaded", reason: nil,
            tunnels: [markedTunnel(id: "t", readOnlyDbUser: true, change: "changed", changed: ["launcher_set"])],
            launchers: [markedLauncher(name: "l", tunnels: ["t"], change: "changed", changed: ["tunnels"])],
            current: "loaded", watcher: "enforce")
        let readOnlyFlipped = EnvPolicyPreview(
            previewId: "p", state: "loaded", reason: nil,
            tunnels: [markedTunnel(id: "t", readOnlyDbUser: true, change: "changed", changed: ["read_only_db_user"])],
            launchers: [markedLauncher(name: "l", tunnels: ["t"], change: "unchanged")],
            current: "loaded", watcher: "enforce")
        let repointed = EnvPolicyPreview(
            previewId: "p", state: "loaded", reason: nil,
            tunnels: [markedTunnel(id: "t", readOnlyDbUser: true, change: "changed", changed: ["target"])],
            launchers: [markedLauncher(name: "l", tunnels: ["t"], change: "unchanged")],
            current: "loaded", watcher: "enforce")
        let observing = EnvPolicyPreview(
            previewId: "p", state: "loaded", reason: nil,
            tunnels: [base], launchers: [markedLauncher(name: "l", tunnels: ["t"], change: "unchanged")],
            current: "loaded", watcher: "observe", settingsChanged: ["watcher"])
        let all = [launcherGranted, readOnlyFlipped, repointed, observing].map { EnvAccessWording.previewSections($0) }
        for i in all.indices { for j in all.indices where i < j { XCTAssertNotEqual(all[i], all[j], "edits \(i) and \(j)") } }
        XCTAssertEqual(all[1].changed.first?.warnings, ["This lets a staging tunnel open without asking."])
        XCTAssertEqual(all[2].changed.first?.warnings, ["This changes where a staging tunnel connects."])
        XCTAssertEqual(all[3].changed.last?.warnings, ["This lets AWS sessions an agent starts outside Nostromo keep running."])
    }
}

// MARK: - Agent-set text cannot pretend to be another row

final class EnvAccessPlainTextTests: XCTestCase {

    private func plain(_ s: String) -> String { EnvAccessWording.plainText(s) }

    func testALongRunOfSpacesCannotPadOneRowOutIntoAnother() throws {
        let hostile = "Perri" + String(repeating: " ", count: 30) + "Closes after: 1 minute"
        XCTAssertEqual(plain(hostile), "Perri Closes after: 1 minute")
        let model = try XCTUnwrap(EnvAccessWording.sheetModel(
            for: EnvTunnelConfirmRequest(requestId: "r", tunnelId: "t", envClass: "production", access: "read",
                                         hostClass: "portal database", launcher: "staging-db", ttlSecs: 900,
                                         focusTag: "tag", expiresAt: "2026-12-16T15:02:00Z"),
            focusName: { _ in hostile }))
        XCTAssertEqual(model.rows.count, 6, "the name cannot add a row")
        XCTAssertEqual(model.rows[4].text, "Asked by: Perri Closes after: 1 minute")
        XCTAssertEqual(model.rows[5].text, "Closes after: 15 minutes", "the real row is still the daemon's")
        XCTAssertFalse(model.rows[4].value.contains("  "))
    }

    func testEveryKindOfWhitespaceRunBecomesOneAsciiSpaceAndTheEndsAreTrimmed() {
        XCTAssertEqual(plain("a\u{3000}b"), "a b", "ideographic space")
        XCTAssertEqual(plain("a\u{2003}\u{2003}b"), "a b", "em space")
        XCTAssertEqual(plain("a\u{00A0}\u{00A0}b"), "a b", "no-break space")
        XCTAssertEqual(plain("a\u{2009} \u{3000}\u{00A0}b"), "a b", "a mixed run")
        XCTAssertEqual(plain("\u{3000}\u{00A0}  x \u{2003}"), "x")
        XCTAssertEqual(plain("   "), "")
    }

    func testBlankLookingCharactersAreRemovedNotKeptAsPadding() {
        for (name, scalar) in [("hangul filler", "\u{3164}"), ("blank braille", "\u{2800}"),
                               ("hangul choseong filler", "\u{115F}"), ("hangul jungseong filler", "\u{1160}"),
                               ("halfwidth hangul filler", "\u{FFA0}")] {
            XCTAssertEqual(plain("a\(scalar)b"), "ab", name)
            XCTAssertEqual(plain("a \(scalar)\(scalar) b"), "a b", "\(name) between spaces")
        }
        XCTAssertEqual(plain("\u{3164}\u{2800}\u{115F}\u{1160}\u{FFA0}"), "", "a label of nothing visible is empty")
    }

    func testDefaultIgnorableCharactersAreRemoved() {
        let scalars: [UInt32] = [0x00AD, 0x034F, 0x061C, 0x17B4, 0x180B, 0x200B, 0x2060, 0xFE00, 0xFEFF, 0xE0001]
        for value in scalars {
            let scalar = String(Unicode.Scalar(value)!)
            XCTAssertEqual(plain("a\(scalar)b"), "ab", "U+\(String(value, radix: 16, uppercase: true))")
        }
    }

    func testOneCharacterStackedWithManyCombiningMarksCannotPassAsShort() {
        let stacked = "e" + String(repeating: "\u{0301}", count: 200)
        XCTAssertEqual(stacked.count, 1, "the input really is one character")
        let result = plain(stacked)
        XCTAssertLessThanOrEqual(result.unicodeScalars.count, EnvAccessWording.scalarLimit)
        XCTAssertLessThanOrEqual(result.count, EnvAccessWording.textLimit)
        XCTAssertTrue(result.hasSuffix("\u{2026}"), "it was cut, so it says so")

        let prefixed = plain("x" + stacked)
        XCTAssertLessThanOrEqual(prefixed.unicodeScalars.count, EnvAccessWording.scalarLimit)
        XCTAssertTrue(prefixed.hasPrefix("x"))
    }

    func testTheScalarCapCutsAtWholeCharactersNeverInsideOne() {
        let cluster = "e\u{0301}\u{0301}\u{0301}"                       // 4 scalars, 1 character
        let result = plain(String(repeating: cluster, count: 40))        // 40 characters, 160 scalars
        XCTAssertLessThanOrEqual(result.unicodeScalars.count, EnvAccessWording.scalarLimit)
        XCTAssertLessThanOrEqual(result.count, EnvAccessWording.textLimit)
        XCTAssertTrue(result.hasSuffix("\u{2026}"))
        let kept = result.dropLast()
        XCTAssertFalse(kept.isEmpty, "a lot of it fits")
        XCTAssertTrue(kept.allSatisfy { String($0) == cluster }, "every kept character is a whole one: \(result.debugDescription)")
    }

    func testTheCapsAreSixtyCharactersAndOneHundredTwentyScalars() {
        XCTAssertEqual(EnvAccessWording.textLimit, 60)
        XCTAssertEqual(EnvAccessWording.scalarLimit, 120)
    }

    func testSeventyPlainCharactersBecomeFiftyNineAndAnEllipsis() {
        XCTAssertEqual(plain(String(repeating: "a", count: 70)), String(repeating: "a", count: 59) + "\u{2026}")
        XCTAssertEqual(plain(String(repeating: "a", count: 61)), String(repeating: "a", count: 59) + "\u{2026}")
    }

    func testTextAtExactlyTheCapsIsUnchanged() {
        let sixty = String(repeating: "a", count: 60)
        XCTAssertEqual(plain(sixty), sixty)
        let twoScalarsEach = String(repeating: "e\u{0301}", count: 60)        // 60 characters, 120 scalars
        XCTAssertEqual(plain(twoScalarsEach), twoScalarsEach)
    }

    func testOrdinaryLabelsPassThroughUntouched() {
        for label in ["portal database", "staging-db", "Cody", "reports database 2", "a b c"] {
            XCTAssertEqual(plain(label), label)
        }
    }
}
