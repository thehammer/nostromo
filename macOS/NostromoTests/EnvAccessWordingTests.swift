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
                       EnvAccessBanner(message: "Production database connection opened for 15 minutes", severity: .info))
        XCTAssertEqual(EnvAccessWording.toast(outcome: "denied", request: production),
                       EnvAccessBanner(message: "Production database connection denied", severity: .info))
        XCTAssertEqual(EnvAccessWording.toast(outcome: "timed_out", request: production),
                       EnvAccessBanner(message: "Production database connection timed out (no answer in 2 minutes)",
                                       severity: .warning))
        XCTAssertEqual(EnvAccessWording.toast(outcome: "approved", request: staging),
                       EnvAccessBanner(message: "Staging database connection opened for 30 minutes", severity: .info))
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

    func testAPreviewLauncherLineFlagsAChangedScript() {
        XCTAssertEqual(EnvAccessWording.previewLauncherLine(
            EnvPolicyPreviewLauncher(name: "staging-db", tunnels: ["a"], hashChanged: false)), "staging-db")
        XCTAssertEqual(EnvAccessWording.previewLauncherLine(
            EnvPolicyPreviewLauncher(name: "staging-db", tunnels: ["a"], hashChanged: true)),
                       "staging-db · script changed")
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
            ("approved", EnvAccessBanner(message: "Production database connection opened for 15 minutes", severity: .info)),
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
                       EnvAccessBanner(message: "Staging database connection opened for 30 minutes", severity: .info))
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
                       "Production database connection opened for 15 minutes")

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

    private func sheet() throws -> String { try app("UI/EnvAccess/TunnelConfirmPresenter.swift") }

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

    func testOpenAsksTheInputGuardBeforeItCanApprove() throws {
        let code = try sheet()
        let tapped = try body(of: "@objc private func openTapped(_ sender: NSButton) {", in: code)
        XCTAssertTrue(tapped.contains("TerminalInputGuard.allowsControl(event: NSApp.currentEvent, control: sender)"), tapped)
        let guardAt = try XCTUnwrap(tapped.range(of: "allowsControl")?.lowerBound)
        let approveAt = try XCTUnwrap(tapped.range(of: "finish(approve: true)")?.lowerBound)
        XCTAssertLessThan(guardAt, approveAt, "the gesture check comes before the approval")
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
        XCTAssertEqual(Set(urls), ["EnvAccessStore.swift", "TunnelConfirmPresenter.swift"],
                       "only the store sends an approval, and only the confirm sheet asks it to")
    }

    func testLoadNeedsAHumanGestureAndActsOnTheDrawnPreview() throws {
        let code = try app("UI/EnvAccess/EnvPolicySheet.swift")
        let load = try XCTUnwrap(code.range(of: #"Button("Load") {"#))
        let tail = String(code[load.upperBound...].prefix(300))
        XCTAssertTrue(tail.contains("guard case .human = gesture() else { return }"), tail)
        XCTAssertTrue(tail.contains("model.load(previewId: preview.previewId)"), tail)
        XCTAssertTrue(code.contains(#"Button("Keep Current") { model.keepCurrent() }.keyboardShortcut(.defaultAction)"#),
                      "Keep Current, not Load, is the default button")
    }
}
