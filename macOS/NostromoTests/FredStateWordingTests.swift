import XCTest
import NostromoKit

// Behavioural spec for the one set of words Fred uses for a source's state (every tab header, the summary
// line and the sidebar badge). Pure: the zone is passed in, so nothing here reads the machine's time zone.
//
// Fixtures: every time is on 2026-12-10 in America/Chicago (CST, UTC-6).

final class FredStateWordingTests: XCTestCase {

    private static let chicago = TimeZone(identifier: "America/Chicago")!
    private let zone = FredStateWordingTests.chicago

    private static func at(_ hour: Int, _ minute: Int) -> Date {
        var cal = Calendar(identifier: .gregorian)
        cal.timeZone = chicago
        var c = DateComponents()
        c.year = 2026; c.month = 12; c.day = 10; c.hour = hour; c.minute = minute
        return cal.date(from: c)!
    }

    private let checkedAt = FredStateWordingTests.at(14, 30)   // 2:30 pm
    private let retryAt = FredStateWordingTests.at(15, 15)     // 3:15 pm

    private let kinds: [FredSourceKind] = [.mail, .calendar, .slack]

    private func status(_ kind: FredSourceKind, _ state: FredSourceState, checked: Bool = true, retry: Bool = true,
                        failing: [String] = [], reason: FredStateReason? = nil) -> FredSourceStatus {
        FredSourceStatus(source: kind, state: state, checkedAt: checked ? checkedAt : nil,
                         retryAt: retry ? retryAt : nil, failingAccounts: failing, hasData: true, reason: reason)
    }

    private func name(_ kind: FredSourceKind) -> String {
        switch kind {
        case .mail: return "Mail"
        case .calendar: return "Calendar"
        case .slack: return "Slack"
        case .unknown: return "Source"
        }
    }

    // MARK: - The words for each state

    func testEveryStateOfEverySourceHasWordsWithExactWording() {
        for state in FredSourceState.allCases {
            for kind in kinds {
                let words = FredStateWording.words(status(kind, state), in: zone, now: checkedAt)
                XCTAssertFalse(words.isEmpty, "\(state) for \(kind) has no words: a new state must be worded")
                let expected: String
                switch state {
                case .live: expected = "Live"
                case .checked: expected = "Checked 2:30 pm"
                case .catchingUp: expected = "Catching up…"
                case .liveOff: expected = "Live updates off · checking every minute"
                case .stale: expected = "Not updated since 2:30 pm · Retry"
                case .rateLimited: expected = "Paused by \(kind == .slack ? "Slack" : "Microsoft") until 3:15 pm"
                case .signedOut: expected = "Sign in to \(name(kind))"
                case .notSetUp: expected = kind == .slack ? "Slack isn't connected" : "\(name(kind)) isn't set up on this Mac"
                case .unknown: expected = "Status unknown"
                }
                XCTAssertEqual(words, expected, "\(state) for \(kind)")
            }
        }
    }

    func testStaleWithoutACheckTimeSaysItCouldNotCheckAndNeverShowsATime() {
        let words = FredStateWording.words(status(.mail, .stale, checked: false), in: zone)
        XCTAssertEqual(words, "Couldn't check yet · Retry")
        XCTAssertNil(words.range(of: #"\d:\d\d"#, options: .regularExpression), "no time to show: \(words)")
        XCTAssertEqual(FredStateWording.words(status(.mail, .stale, checked: false), in: zone, includesRetry: false),
                       "Couldn't check yet")
    }

    func testAHeaderThatDrawsItsOwnRetryButtonAsksForWordsWithoutTheRetrySuffix() {
        for kind in kinds {
            let words = FredStateWording.words(status(kind, .stale), in: zone, includesRetry: false)
            XCTAssertEqual(words, "Not updated since 2:30 pm")
            XCTAssertFalse(words.contains("Retry"))
        }
    }

    func testRateLimitedWithoutARetryTimeStillSaysWhoPaused() {
        XCTAssertEqual(FredStateWording.words(status(.calendar, .rateLimited, retry: false), in: zone),
                       "Paused by Microsoft")
        XCTAssertEqual(FredStateWording.words(status(.slack, .rateLimited, retry: false), in: zone),
                       "Paused by Slack")
    }

    func testOnlyLiveUpdatesOffAndStaleOfferARetry() {
        for state in FredSourceState.allCases {
            let expected = state == .liveOff || state == .stale
            XCTAssertEqual(FredStateWording.offersRetry(state), expected, "\(state)")
        }
    }

    func testFailingAccountsAreNamedAfterTheStateWords() {
        let words = FredStateWording.words(status(.mail, .stale, failing: ["work", "home"]), in: zone,
                                           includesRetry: false)
        XCTAssertEqual(words, "Not updated since 2:30 pm · work, home not updated")
        let live = FredStateWording.words(status(.mail, .checked, failing: ["work"]), in: zone)
        XCTAssertEqual(live, "Checked 2:30 pm · work not updated")
    }

    func testTimesAreReadInTheGivenZone() {
        let eastern = TimeZone(identifier: "America/New_York")!
        XCTAssertEqual(FredStateWording.words(status(.mail, .checked), in: eastern), "Checked 3:30 pm")
    }

    // MARK: - The summary line

    private func row(_ id: String, _ source: FredSourceKind = .mail, _ kind: NeedsYouKind = .unreadMail) -> NeedsYouRow {
        NeedsYouRow(id: id, source: source, kind: kind, title: "Title \(id)")
    }

    private var healthy: [FredSourceStatus] {
        [status(.mail, .live), status(.calendar, .checked)]
    }

    func testSummaryShowsTheCountWhenEverySourceIsLiveOrChecked() {
        let needs = FredNeedsYouSnapshot(rows: (1...4).map { row("m\($0)") }, count: 4, summary: .hasItems)
        XCTAssertEqual(FredStateWording.summary(needsYou: needs, sources: healthy, in: zone), "Needs you · 4")
    }

    func testSummarySaysNothingNeedsYouOnlyWhenTheDaemonSaysClear() {
        let clear = FredNeedsYouSnapshot(rows: [], count: 0, summary: .clear)
        XCTAssertEqual(FredStateWording.summary(needsYou: clear, sources: healthy, in: zone), "Nothing needs you")
    }

    func testSummaryNeverSaysNothingNeedsYouWhenTheDaemonDoesNotKnow() {
        let unknown = FredNeedsYouSnapshot(rows: [], count: 0, summary: .unknown)
        XCTAssertEqual(FredStateWording.summary(needsYou: unknown, sources: healthy, in: zone), "Checking…")
        XCTAssertEqual(FredStateWording.summary(needsYou: nil, sources: healthy, in: zone), "Checking…")
        XCTAssertEqual(FredStateWording.summary(needsYou: nil, sources: [], in: zone), "Checking…")
    }

    func testSummaryNamesTheTroubledSourceInsteadOfACount() {
        let needs = FredNeedsYouSnapshot(rows: [row("m1")], count: 1, summary: .hasItems)
        let sources = [status(.mail, .live), status(.calendar, .stale)]
        XCTAssertEqual(FredStateWording.summary(needsYou: needs, sources: sources, in: zone),
                       "Calendar · Not updated since 2:30 pm · Retry")
    }

    func testSummaryNeverClaimsNothingNeedsYouWhileASourceIsTroubled() {
        let clear = FredNeedsYouSnapshot(rows: [], count: 0, summary: .clear)
        let sources = [status(.mail, .signedOut), status(.calendar, .live)]
        XCTAssertEqual(FredStateWording.summary(needsYou: clear, sources: sources, in: zone),
                       "Mail · Sign in to Mail")
    }

    func testSummaryUsesTheDaemonsWorstSourceOverTheOrderOfTheSourcesList() {
        let worst = status(.calendar, .signedOut)
        let needs = FredNeedsYouSnapshot(rows: [row("m1")], count: 1, summary: .hasItems, worst: worst)
        let sources = [status(.mail, .stale), worst]
        XCTAssertEqual(FredStateWording.summary(needsYou: needs, sources: sources, in: zone),
                       "Calendar · Sign in to Calendar")
    }

    func testSummaryFallsBackToTheFirstTroubledSourceWhenTheDaemonNamesNoWorst() {
        let needs = FredNeedsYouSnapshot(rows: [row("m1")], count: 1, summary: .hasItems, worst: nil)
        let sources = [status(.mail, .stale), status(.calendar, .signedOut)]
        XCTAssertEqual(FredStateWording.summary(needsYou: needs, sources: sources, in: zone),
                       "Mail · Not updated since 2:30 pm · Retry")
    }

    // MARK: - Slack's reasons (job S1e)

    func testSlackWordsForEachStateAndReason() {
        struct Case {
            let state: FredSourceState; let reason: FredStateReason?; let host: String?
            let withAction: String; let withoutAction: String
        }
        let cases: [Case] = [
            Case(state: .notSetUp, reason: nil, host: nil,
                 withAction: "Slack isn't connected", withoutAction: "Slack isn't connected"),
            Case(state: .notSetUp, reason: .elsewhere, host: "kobe",
                 withAction: "Slack is on kobe", withoutAction: "Slack is on kobe"),
            Case(state: .notSetUp, reason: .elsewhere, host: nil,
                 withAction: "Slack is on another Mac", withoutAction: "Slack is on another Mac"),
            Case(state: .notSetUp, reason: .unsupported, host: nil,
                 withAction: "Slack isn't available on this Mac", withoutAction: "Slack isn't available on this Mac"),
            Case(state: .signedOut, reason: .signInEnded, host: nil,
                 withAction: "Slack sign-in ended · Sign in", withoutAction: "Slack sign-in ended"),
            Case(state: .signedOut, reason: .keychainDenied, host: nil,
                 withAction: "Nostromo can't read the Slack sign-in from the Keychain · Try again",
                 withoutAction: "Nostromo can't read the Slack sign-in from the Keychain"),
            Case(state: .liveOff, reason: .socketModeOff, host: nil,
                 withAction: "Live updates off · Socket Mode is off in the Slack app's settings · checking every minute",
                 withoutAction: "Live updates off · Socket Mode is off in the Slack app's settings · checking every minute"),
            Case(state: .liveOff, reason: .appTokenInvalid, host: nil,
                 withAction: "Live updates off · the app-level token was revoked · Sign in again",
                 withoutAction: "Live updates off · the app-level token was revoked"),
            Case(state: .signedOut, reason: nil, host: nil,
                 withAction: "Sign in to Slack", withoutAction: "Sign in to Slack"),
        ]
        for c in cases {
            let s = status(.slack, c.state, reason: c.reason)
            let label = "\(c.state) \(String(describing: c.reason)) host \(String(describing: c.host))"
            XCTAssertEqual(FredStateWording.words(s, in: zone, includesRetry: true, elsewhereHost: c.host, now: checkedAt),
                           c.withAction, label)
            XCTAssertEqual(FredStateWording.words(s, in: zone, includesRetry: false, elsewhereHost: c.host, now: checkedAt),
                           c.withoutAction, label)
        }
    }

    func testOtherSourcesKeepTheirWordsWhateverSlackSays() {
        XCTAssertEqual(FredStateWording.words(status(.mail, .notSetUp), in: zone), "Mail isn't set up on this Mac")
        XCTAssertEqual(FredStateWording.words(status(.calendar, .notSetUp), in: zone), "Calendar isn't set up on this Mac")
        XCTAssertEqual(FredStateWording.words(status(.mail, .signedOut), in: zone), "Sign in to Mail")
        XCTAssertEqual(FredStateWording.words(status(.mail, .liveOff), in: zone), "Live updates off · checking every minute")
    }

    func testSlackActionForEachStateAndReason() {
        typealias Action = FredStateWording.SlackAction
        let cases: [(FredSourceState, FredStateReason?, Action?)] = [
            (.notSetUp, nil, .connect),
            (.notSetUp, .elsewhere, nil),
            (.notSetUp, .unsupported, nil),
            (.signedOut, .signInEnded, .signIn),
            (.signedOut, .keychainDenied, .tryAgain),
            (.liveOff, .appTokenInvalid, .signIn),
            (.liveOff, .socketModeOff, .retry),
            (.stale, nil, .retry),
            (.live, nil, nil),
            (.checked, nil, nil),
        ]
        for (state, reason, expected) in cases {
            XCTAssertEqual(FredStateWording.slackAction(status(.slack, state, reason: reason)), expected,
                           "\(state) \(String(describing: reason))")
        }
    }

    func testTheSummaryNamesTheHostWhenSlackIsOnAnotherMac() {
        let sources = [status(.mail, .live), status(.calendar, .checked),
                       status(.slack, .notSetUp, reason: .elsewhere)]
        XCTAssertEqual(FredStateWording.summary(needsYou: nil, sources: sources, in: zone, elsewhereHost: "kobe"),
                       "Slack · Slack is on kobe")
        XCTAssertEqual(FredStateWording.summary(needsYou: nil, sources: sources, in: zone),
                       "Slack · Slack is on another Mac")
    }

    // MARK: - Disconnected and not-current

    func testSummarySaysNotConnectedWhenDisconnectedEvenIfTheLastReadWasClear() {
        let clear = FredNeedsYouSnapshot(rows: [], count: 0, summary: .clear)
        let words = FredStateWording.summary(needsYou: clear, sources: healthy, in: zone, isConnected: false)
        XCTAssertEqual(words, "Not connected")
    }

    func testSummarySaysCheckingWhenConnectedButTheListIsNotCurrentAndNeverClear() {
        let clear = FredNeedsYouSnapshot(rows: [], count: 0, summary: .clear)
        let words = FredStateWording.summary(needsYou: clear, sources: healthy, in: zone, isConnected: true, isCurrent: false)
        XCTAssertEqual(words, "Checking…")
        XCTAssertEqual(FredStateWording.summary(needsYou: clear, sources: healthy, in: zone, isConnected: true, isCurrent: true),
                       "Nothing needs you", "a fresh current frame shows it again")
    }

    // MARK: - A retry time already behind us

    func testRateLimitedWithARetryTimeInThePastShowsNoClockTimeAndSaysItWillCheckAgain() {
        let s = status(.mail, .rateLimited)   // retry at 3:15 pm
        let words = FredStateWording.words(s, in: zone, now: Self.at(15, 30))
        XCTAssertTrue(words.contains("Checking again shortly"), words)
        XCTAssertNil(words.range(of: #"\d:\d\d"#, options: .regularExpression), "no time to show: \(words)")
        XCTAssertFalse(words.contains("until"))
    }

    func testRateLimitedWithARetryTimeInTheFutureKeepsUntilTheTime() {
        let words = FredStateWording.words(status(.mail, .rateLimited), in: zone, now: Self.at(15, 0))
        XCTAssertEqual(words, "Paused by Microsoft until 3:15 pm")
    }
}

// Behavioural spec for the optional `archive` field of the Mac mailbox frame (permission to archive mail) and
// the capability it gives the UI. JSON is written as the daemon sends it.

final class FredArchiveConsentDecodeTests: XCTestCase {

    private typealias Status = FredArchiveConsentState.Status

    private static let writePrompt = """
    {"verification_uri":"https://microsoft.com/devicelogin","user_code":"WRITE-123",\
    "expires_at":"2026-12-10T21:15:00Z","kind":"device_code","account":"work","provider":"microsoft"}
    """

    private func mailbox(archive: String?, extra: String = #""state":"fresh""#) throws -> MailboxSnapshot {
        let field = archive.map { #","archive":\#($0)"# } ?? ""
        let json = """
        {"unread_count":3,"items":[],"stale":false,"updated_at":"2026-12-10T20:30:00Z",\(extra)\(field)}
        """
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .iso8601
        return try decoder.decode(MailboxSnapshot.self, from: Data(json.utf8))
    }

    private func capability(archive: String?) throws -> FredArchiveCapability {
        FredArchiveConsentState.capability(try mailbox(archive: archive).archive)
    }

    // MARK: - Every status

    func testEveryStatusDecodesAndGivesItsCapability() throws {
        let cases: [(wire: String, status: Status, capability: FredArchiveCapability)] = [
            ("granted", .granted, .on),
            ("needs_consent", .needsConsent, .off),
            ("declined", .declined, .failed),
            ("admin_approval_required", .adminApprovalRequired, .adminApprovalRequired),
            ("off", .off, .off),
        ]
        for c in cases {
            let archive = try mailbox(archive: #"{"status":"\#(c.wire)"}"#).archive
            XCTAssertEqual(archive?.status, c.status, c.wire)
            XCTAssertNil(archive?.prompt, c.wire)
            XCTAssertEqual(FredArchiveConsentState.capability(archive), c.capability, c.wire)
        }
    }

    func testAMessageFromTheDaemonDoesNotStopTheStatusDecoding() throws {
        let archive = try mailbox(archive: #"{"status":"declined","message":"The sign-in code expired."}"#).archive
        XCTAssertEqual(archive?.status, Status.declined)
    }

    // MARK: - The sign-in prompt

    func testNeedsConsentWithAPromptIsSigningInAndCarriesThePrompt() throws {
        let snapshot = try mailbox(archive: #"{"status":"needs_consent","prompt":\#(Self.writePrompt)}"#)
        let prompt = try XCTUnwrap(snapshot.archive?.prompt)
        XCTAssertEqual(prompt.verificationUri, "https://microsoft.com/devicelogin")
        XCTAssertEqual(prompt.userCode, "WRITE-123")
        XCTAssertEqual(prompt.expiresAt, ISO8601DateFormatter().date(from: "2026-12-10T21:15:00Z"))
        XCTAssertEqual(prompt.kind, "device_code")
        XCTAssertEqual(prompt.account, "work")
        XCTAssertEqual(prompt.provider, "microsoft")
        XCTAssertEqual(FredArchiveConsentState.capability(snapshot.archive), .signingIn)
    }

    func testAPromptDoesNotTurnAnotherStatusIntoSigningIn() throws {
        let cases: [(String, FredArchiveCapability)] = [
            ("granted", .on),
            ("declined", .failed),
            ("admin_approval_required", .adminApprovalRequired),
            ("off", .off),
            ("something_new", .unsupported),
        ]
        for (wire, expected) in cases {
            XCTAssertEqual(try capability(archive: #"{"status":"\#(wire)","prompt":\#(Self.writePrompt)}"#),
                           expected, wire)
        }
    }

    // MARK: - Absent, unknown and malformed

    func testADaemonThatSendsNoArchiveFieldIsUnsupported() throws {
        for archive in [nil, "null"] {
            let snapshot = try mailbox(archive: archive)
            XCTAssertNil(snapshot.archive)
            XCTAssertEqual(FredArchiveConsentState.capability(snapshot.archive), .unsupported)
        }
    }

    func testAStatusThisAppDoesNotKnowIsUnrecognizedAndUnsupported() throws {
        for wire in ["something_new", "GRANTED", ""] {
            let archive = try mailbox(archive: #"{"status":"\#(wire)"}"#).archive
            XCTAssertEqual(archive?.status, Status.unrecognized, wire)
            XCTAssertEqual(FredArchiveConsentState.capability(archive), .unsupported, wire)
        }
    }

    func testAMalformedArchiveValueIsDroppedAndTheRestOfTheMailboxStillDecodes() throws {
        let malformed = [#""granted""#, "5", "true", "[]", "{}", #"{"status":3}"#, #"{"status":null}"#]
        for value in malformed {
            let snapshot = try mailbox(archive: value)
            XCTAssertNil(snapshot.archive, value)
            XCTAssertEqual(snapshot.unreadCount, 3, value)
            XCTAssertEqual(snapshot.state, SourceState.fresh, value)
            XCTAssertNotNil(snapshot.updatedAt, value)
        }
    }

    func testAMalformedPromptNeverFailsTheMailboxOrLooksLikeASignIn() throws {
        for prompt in [#""nope""#, "{}", #"{"user_code":"WRITE-123"}"#] {
            let snapshot = try mailbox(archive: #"{"status":"needs_consent","prompt":\#(prompt)}"#)
            XCTAssertEqual(snapshot.unreadCount, 3, prompt)
            XCTAssertNil(snapshot.archive?.prompt, prompt)
            XCTAssertNotEqual(FredArchiveConsentState.capability(snapshot.archive), .signingIn, prompt)
        }
    }

    // MARK: - Separate from the read sign-in

    func testAWriteSignInNeverBecomesTheMailboxSignInOrChangesItsState() throws {
        let archive = #"{"status":"needs_consent","prompt":\#(Self.writePrompt)}"#
        // With a wire state, and with the state derived as for an older daemon.
        let cases: [(extra: String, state: SourceState)] = [
            (#""state":"fresh""#, .fresh),
            (#""state":"stale""#, .stale),
            (#""error":null"#, .fresh),
        ]
        for c in cases {
            let snapshot = try mailbox(archive: archive, extra: c.extra)
            XCTAssertNotNil(snapshot.archive?.prompt, c.extra)
            XCTAssertNil(snapshot.authPrompt, c.extra)
            XCTAssertEqual(snapshot.state, c.state, c.extra)
        }
    }

    func testTheReadSignInPromptAndTheWriteOneStayApart() throws {
        let readPrompt = Self.writePrompt.replacingOccurrences(of: "WRITE-123", with: "READ-999")
        let snapshot = try mailbox(archive: #"{"status":"needs_consent","prompt":\#(Self.writePrompt)}"#,
                                   extra: #""auth_prompt":\#(readPrompt)"#)
        XCTAssertEqual(snapshot.authPrompt?.userCode, "READ-999")
        XCTAssertEqual(snapshot.archive?.prompt?.userCode, "WRITE-123")
        XCTAssertEqual(snapshot.state, SourceState.unauthenticated)
    }
}
