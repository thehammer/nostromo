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
                        failing: [String] = []) -> FredSourceStatus {
        FredSourceStatus(source: kind, state: state, checkedAt: checked ? checkedAt : nil,
                         retryAt: retry ? retryAt : nil, failingAccounts: failing, hasData: true)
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
                case .notSetUp: expected = "\(name(kind)) isn't set up on this Mac"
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
