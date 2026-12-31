import XCTest
import AppKit
import struct NostromoKit.PerriAutoRules

// What Perri's auto mode says on this Mac: the headline, the detail under it, the banner, the buttons, the rules
// shown before turning it on, and the lines of "Recent".
//
//   1. Every state the daemon can report has its own words and offers only what can be done in it. A state this
//      build cannot read can still be turned off.
//   2. Times are "11:06 am" on the same day and "Nov 18, 11:06 am" on another, in the model's own time zone.
//   3. A link is made only for a posted review in a repository named plainly `owner/name`.
//   4. Auto mode has no limit of its own and no repository list, so nothing here may speak of one.
//
// The states come from the daemon's goldens. In them it was turned on 2026-11-18 11:06 UTC by a click on that
// Mac, last posted at 12:06, ended (where it ended) on 2026-11-19 11:06, is due to be kept on 2026-11-25 and
// lapses 2026-11-28 11:06.

private let utc = TimeZone(identifier: "UTC")!
private let armedDay = DSS.date(11, 18, 13, 0)
private let endedDay = DSS.date(11, 19, 13, 0)
private let dueDay = DSS.date(11, 25, 12, 0)

private let workLine = "Your iPhone or iPad can see it and turn it off. Turning it on and keeping it on happen here."

private func model(_ state: PerriAutoStateWire?, notice: PerriAutoNotice? = nil, supported: Bool = true,
                   offline: Bool = false, now: Date = endedDay, zone: TimeZone = utc) -> PerriAutoModeModel {
    PerriAutoModeModel(state: state, notice: notice, supported: supported, offline: offline, now: now, timeZone: zone)
}

private func golden(_ name: String, _ mutate: (inout [String: Any]) -> Void = { _ in }) throws -> PerriAutoStateWire {
    try PerriAutoGoldens.state(name, mutate)
}

// MARK: - The state line

final class PerriAutoModeModelTests: XCTestCase {

    private let onRest = " \u{00B7} posts Perri's recommendations without asking \u{00B7} 3 posted"

    func testOnSaysSoWithHowManyItPostedWhoTurnedItOnAndWhen() throws {
        let m = model(try golden("on"), now: armedDay)
        XCTAssertEqual(m.headlineLead, "Auto mode on")
        XCTAssertEqual(m.headlineRest, onRest)
        XCTAssertEqual(m.headline, "Auto mode on" + onRest)
        XCTAssertTrue(m.isOn)
        XCTAssertEqual(m.detailLine, "Turned on on this Mac \u{00B7} 11:06 am \u{00B7} last post 12:06 pm")
        XCTAssertNil(m.bannerLine)
        XCTAssertNil(m.noticeLine)
        XCTAssertEqual(m.buttons, [.turnOff])
    }

    func testTheCountOfPostsIsTheDaemons() throws {
        let m = model(try golden("on") { $0["posts_since_armed"] = 41 })
        XCTAssertTrue(m.headline.hasSuffix(" \u{00B7} 41 posted"), m.headline)
    }

    func testBeforeAnyPostItSaysThereIsNoneYet() throws {
        let m = model(try golden("on") {
            $0["posts_since_armed"] = 0
            $0["last_post_at_ms"] = nil
        }, now: armedDay)
        XCTAssertEqual(m.detailLine, "Turned on on this Mac \u{00B7} 11:06 am \u{00B7} last post none yet")
    }

    func testTurnedOnFromADeviceNamesIt() throws {
        let m = model(try golden("on") { $0["armed_by"] = ["kind": "device", "name": "Sample iPhone"] }, now: armedDay)
        XCTAssertEqual(m.detailLine, "Turned on from Sample iPhone \u{00B7} 11:06 am \u{00B7} last post 12:06 pm")
    }

    func testATimeOnAnotherDayCarriesItsDate() throws {
        let m = model(try golden("on"), now: DSS.date(11, 20, 9, 0))
        XCTAssertEqual(m.detailLine,
                       "Turned on on this Mac \u{00B7} Nov 18, 11:06 am \u{00B7} last post Nov 18, 12:06 pm")
    }

    func testTimesAreInTheModelsOwnZone() throws {
        let chicagoWinter = TimeZone(secondsFromGMT: -6 * 3600)!
        let m = model(try golden("on"), now: armedDay, zone: chicagoWinter)
        XCTAssertEqual(m.detailLine, "Turned on on this Mac \u{00B7} 5:06 am \u{00B7} last post 6:06 am")
    }

    func testDueToBeKeptOnStillReadsOnAndSaysWhenItTurnsOff() throws {
        let m = model(try golden("reconfirm_due"), now: dueDay)
        XCTAssertEqual(m.headline, "Auto mode on" + onRest)
        XCTAssertTrue(m.isOn, "it is still posting")
        XCTAssertEqual(m.bannerLine,
                       "Auto mode has been on for 7 days. It turns off at Nov 28, 11:06 am unless you keep it on.")
        XCTAssertEqual(m.buttons, [.keepOn, .turnOff])
    }

    func testOnItsLastDayTheBannerSaysOnlyTheTime() throws {
        let m = model(try golden("reconfirm_due"), now: DSS.date(11, 28, 8, 0))
        XCTAssertEqual(m.bannerLine,
                       "Auto mode has been on for 7 days. It turns off at 11:06 am unless you keep it on.")
    }

    func testTheButtonsAreNamedForWhatTheyDo() {
        XCTAssertEqual(PerriAutoModeModel.Button.turnOn.title, "Turn on\u{2026}")
        XCTAssertEqual(PerriAutoModeModel.Button.keepOn.title, "Keep it on")
        XCTAssertEqual(PerriAutoModeModel.Button.turnOff.title, "Turn off")
    }

    func testNeverTurnedOnIsJustOffWithAWayToTurnItOn() throws {
        let m = model(try golden("off"))
        XCTAssertEqual(m.headline, "Auto mode: off")
        XCTAssertFalse(m.isOn)
        XCTAssertNil(m.detailLine)
        XCTAssertNil(m.bannerLine)
        XCTAssertEqual(m.buttons, [.turnOn])
    }

    func testOffSaysWhoTurnedItOffAndWhen() throws {
        let fromDevice = model(try golden("off_by_device"))
        XCTAssertEqual(fromDevice.headline, "Auto mode: off")
        XCTAssertEqual(fromDevice.detailLine, "Turned off from Sample iPhone \u{00B7} 11:06 am")
        XCTAssertEqual(fromDevice.buttons, [.turnOn])

        let onMac = model(try golden("off_by_device") { $0["ended_by"] = ["kind": "mac", "name": "mac-b"] })
        XCTAssertEqual(onMac.detailLine, "Turned off on this Mac \u{00B7} 11:06 am")

        let fromShell = model(try golden("off_by_device") { $0["ended_by"] = ["kind": "local", "name": ""] },
                              now: DSS.date(11, 21, 9, 0))
        XCTAssertEqual(fromShell.detailLine, "Turned off from the command line \u{00B7} Nov 19, 11:06 am")
    }

    func testEachTripSaysWhyItTurnedItselfOff() throws {
        let cases = [
            ("tripped_github_refused", "GitHub refused a review"),
            ("tripped_github_rate_limited", "GitHub is limiting reviews"),
            ("tripped_outcome_unknown", "a review's result is unknown: check it on GitHub"),
            ("tripped_repeated_failures", "three reviews in a row were not posted"),
        ]
        for (name, why) in cases {
            let m = model(try golden(name))
            XCTAssertEqual(m.headline, "Auto mode turned itself off: \(why)", name)
            XCTAssertFalse(m.isOn, name)
            XCTAssertEqual(m.buttons, [.turnOn], name)
        }
    }

    func testEachLapseSaysWhyItEnded() throws {
        let cases = [
            ("lapsed_not_reconfirmed", "it was not kept on after 7 days"),
            ("lapsed_identity_changed", "the GitHub account changed"),
            ("lapsed_rules_changed", "Nostromo's auto-mode rules changed: look at them again"),
        ]
        for (name, why) in cases {
            let m = model(try golden(name))
            XCTAssertEqual(m.headline, "Auto mode lapsed: \(why)", name)
            XCTAssertFalse(m.isOn, name)
            XCTAssertEqual(m.buttons, [.turnOn], name)
        }
    }

    func testAReasonThisBuildDoesNotKnowStillSaysItEnded() throws {
        let trip = model(try golden("tripped_github_refused") { $0["trip"] = "something_new" })
        XCTAssertEqual(trip.headline, "Auto mode turned itself off")
        XCTAssertEqual(trip.buttons, [.turnOn])
        let lapse = model(try golden("lapsed_not_reconfirmed") { $0["lapse"] = nil })
        XCTAssertEqual(lapse.headline, "Auto mode lapsed")
    }

    func testUnavailableSaysWhatIsMissingAndOffersNothing() throws {
        let cases = [("unavailable_perri_disabled", "Perri is not set up here"),
                     ("unavailable_no_login", "GitHub is not signed in")]
        for (name, why) in cases {
            let m = model(try golden(name))
            XCTAssertEqual(m.headline, "Auto mode is not available on this Mac", name)
            XCTAssertEqual(m.detailLine, why, name)
            XCTAssertFalse(m.isOn, name)
            XCTAssertTrue(m.buttons.isEmpty, name)
        }
    }

    func testAStateThisBuildCannotReadCanStillBeTurnedOff() throws {
        let m = model(try golden("on") { $0["state"] = "hibernating" })
        XCTAssertEqual(m.headline, "Auto mode: update Nostromo to see it")
        XCTAssertEqual(m.buttons, [.turnOff])
    }

    func testBeforeTheDaemonHasSaidItIsCheckingAndOffersNothing() {
        let m = model(nil)
        XCTAssertEqual(m.headline, "Auto mode: checking\u{2026}")
        XCTAssertFalse(m.isOn)
        XCTAssertTrue(m.buttons.isEmpty)
    }

    func testDisconnectedItSaysSoAndOffersNothingWhateverItLastKnew() throws {
        let lastKnown: [PerriAutoStateWire?] = [try golden("on"), try golden("off"), try golden("reconfirm_due"), nil]
        for state in lastKnown {
            let m = model(state, supported: false, offline: true)
            XCTAssertEqual(m.headline, "Auto mode: not connected to the Nostromo daemon")
            XCTAssertTrue(m.buttons.isEmpty)
            XCTAssertNil(m.bannerLine)
            XCTAssertFalse(m.isOn, "what was on when the link dropped is not claimed now")
        }
    }

    func testADaemonWithoutAutoModeSaysItNeedsAnUpdate() {
        let m = model(nil, supported: false)
        XCTAssertEqual(m.headline, "Needs an updated Nostromo daemon")
        XCTAssertTrue(m.buttons.isEmpty)
    }

    func testAFailureIsSaidBesideTheState() throws {
        let cases: [(PerriAutoNotice, String)] = [
            (.rulesChanged, "The rules changed: look again"),
            (.couldNotTurnOn, "Could not turn on: try again"),
            (.couldNotTurnOff, "Could not turn off: try again"),
            (.unavailable, "Auto mode is not available on this Mac"),
            (.updateNostromo, "Update Nostromo to turn auto mode on here"),
        ]
        for (notice, words) in cases {
            XCTAssertEqual(notice.text, words)
            XCTAssertEqual(model(try golden("off"), notice: notice).noticeLine, words)
        }
    }
}

// MARK: - The rules as this Mac shows them

final class PerriAutoMacRulesTests: XCTestCase {

    private func rules() throws -> PerriAutoRules { try XCTUnwrap(PerriAutoRules.rules(for: 1)) }

    func testTheRulesNameTheAccountItPostsAs() throws {
        let lines = try rules().macLines(account: "octocat", hostEgress: .personal)
        XCTAssertEqual(lines.first, "Posts as octocat on any repository it can review.")
    }

    func testOnAWorkMacTheRulesAlsoSayWhatADeviceCanDo() throws {
        let shared = try rules().lines(postsAs: "octocat")
        XCTAssertEqual(try rules().macLines(account: "octocat", hostEgress: .work), shared + [workLine])
    }

    func testAnywhereElseTheRulesAreExactlyTheOnesThePhoneShows() throws {
        for egress in [PerriAutoHostEgress.personal, .standalone, .unknown] {
            XCTAssertEqual(try rules().macLines(account: "octocat", hostEgress: egress),
                           try rules().lines(postsAs: "octocat"), "\(egress)")
        }
    }
}

// MARK: - Recent

final class PerriAutoLogLineTests: XCTestCase {

    private let sameDay = DSS.date(11, 18, 15, 0)

    private func line(_ object: [String: Any], now: Date? = nil) throws -> PerriAutoLogLine {
        PerriAutoLogLine(try PerriAutoGoldens.row(object), now: now ?? sameDay, timeZone: utc)
    }

    private func goldenRow(_ event: String, _ mutate: (inout [String: Any]) -> Void = { _ in }) throws
        -> [String: Any] {
        var row = try XCTUnwrap(try PerriAutoGoldens.goldenRows().first { $0["event"] as? String == event }, event)
        mutate(&row)
        return row
    }

    func testAPostedApprovalSaysWhereWithAShortHeadAndALinkToThatReview() throws {
        let posted = try line(try goldenRow("posted"))
        XCTAssertEqual(posted.words, "Approved owner/repo #42")
        XCTAssertEqual(posted.time, "11:06 am")
        XCTAssertEqual(posted.head, "0123456")
        XCTAssertEqual(posted.url?.absoluteString,
                       "https://github.com/owner/repo/pull/42#pullrequestreview-1234567890")
    }

    func testARowFromAnotherDayCarriesItsDate() throws {
        XCTAssertEqual(try line(try goldenRow("posted"), now: DSS.date(11, 22, 9, 0)).time, "Nov 18, 11:06 am")
    }

    func testAPostedChangeRequestAndAReviewOfAnUnknownKindSayWhatTheyWere() throws {
        XCTAssertEqual(try line(try goldenRow("posted") { $0["review_event"] = "request_changes" }).words,
                       "Requested changes on owner/repo #42")
        XCTAssertEqual(try line(try goldenRow("posted") { $0["review_event"] = "something_new" }).words,
                       "Posted on owner/repo #42")
        XCTAssertEqual(try line(try goldenRow("posted") { $0["review_event"] = nil }).words,
                       "Posted on owner/repo #42")
    }

    func testAPlainlyNamedRepositoryIsLinkedWhateverItsPunctuation() throws {
        let posted = try line(try goldenRow("posted") { $0["repo"] = "Sample-Org/sample_app.swift-2" })
        XCTAssertEqual(posted.url?.absoluteString,
                       "https://github.com/Sample-Org/sample_app.swift-2/pull/42#pullrequestreview-1234567890")
    }

    func testARepositoryThatIsNotPlainlyOwnerAndNameIsNeverLinked() throws {
        let odd = ["owner", "owner/repo/extra", "/repo", "owner/", "owner/..", "../repo", "owner/re po",
                   "owner/repo?tab=x", "owner/repo#1", "owner/repo%2F..", "evil.example@host/repo",
                   "https://evil.example/repo", ""]
        for repo in odd {
            XCTAssertNil(try line(try goldenRow("posted") { $0["repo"] = repo }).url, "\u{201C}\(repo)\u{201D}")
        }
    }

    func testOnlyAPostedReviewIsLinked() throws {
        for row in try PerriAutoGoldens.goldenRows() where row["event"] as? String != "posted" {
            var row = row
            // Even a row that carried a review id would not be a review that stands.
            if row["event"] as? String == "not_posted" { row["review_id"] = 99 }
            XCTAssertNil(try line(row).url, "\(row["event"] ?? "?")")
        }
    }

    func testAPrAutoModeLeftSaysWhy() throws {
        XCTAssertEqual(try line(try goldenRow("skipped")).words, "Not posted: her text has a link, mention or HTML")
        XCTAssertEqual(try line(try goldenRow("skipped") { $0["reason"] = "author_not_trusted" }).words,
                       "Not posted: the author is not a member or collaborator")
        XCTAssertEqual(try line(try goldenRow("skipped") { $0["reason"] = "own_pr" }).words,
                       "Not posted: authored by you: not auto-reviewed")
        XCTAssertEqual(try line(try goldenRow("skipped")).head, "0123456")
    }

    func testAReviewThatWasNotPostedSaysWhy() throws {
        XCTAssertEqual(try line(try goldenRow("not_posted")).words,
                       "Not posted: Changed on GitHub since Perri read it")
    }

    func testTurningItOnKeepingItOnAndTurningItOffSayWho() throws {
        XCTAssertEqual(try line(try goldenRow("armed")).words, "Turned on on this Mac")
        XCTAssertEqual(try line(try goldenRow("reconfirmed")).words, "Kept on on this Mac")
        XCTAssertEqual(try line(try goldenRow("turned_off")).words, "Turned off on this Mac")

        let device = ["kind": "device", "name": "Sample iPhone"]
        XCTAssertEqual(try line(try goldenRow("armed") { $0["by"] = device }).words, "Turned on from Sample iPhone")
        XCTAssertEqual(try line(try goldenRow("turned_off") { $0["by"] = ["kind": "device", "name": ""] }).words,
                       "Turned off from a device")
        XCTAssertEqual(try line(try goldenRow("turned_off") { $0["by"] = ["kind": "local", "name": ""] }).words,
                       "Turned off from the command line")
    }

    func testTrippingAndLapsingSayWhy() throws {
        XCTAssertEqual(try line(try goldenRow("tripped")).words, "Turned itself off: GitHub refused a review")
        XCTAssertEqual(try line(try goldenRow("lapsed")).words, "Lapsed: it was not kept on after 7 days")
    }

    func testAnEventThisBuildDoesNotKnowAsksForAnUpdate() throws {
        let unknown = try line(try goldenRow("armed") { $0["event"] = "teleported" })
        XCTAssertEqual(unknown.words, "Update Nostromo to read this")
        XCTAssertNil(unknown.url)
    }

    func testARowWithNoHeadShowsNone() throws {
        XCTAssertNil(try line(try goldenRow("armed")).head)
    }
}

// MARK: - No limit, no repository list

/// Auto mode posts on any repository and has no limit of its own. No sentence it can put on this Mac may suggest
/// otherwise.
final class PerriAutoNoLimitWordsTests: XCTestCase {

    private let forbidden = ["this hour", "per hour", "an hour", "\\bof \\d+", "\\d+ of\\b", "limit of \\d",
                             "\\d+ per\\b", "repository list", "repositories:", "list of repositor",
                             "allow[- ]?list", "allowed repositor"]

    /// The reasons the daemon still writes (`repo_not_allowed` and `rate_limit` are only read from old records).
    private let skipReasons = ["own_pr", "recommendation", "low_confidence", "checks_incomplete", "commands_denied",
                               "secret_in_draft", "batch_member", "ci_not_green", "unsafe_text", "author_not_trusted",
                               "already_reviewed", "identity_changed"]

    private func assertNoLimitWords(_ strings: [String], file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertFalse(strings.isEmpty, "harness", file: file, line: line)
        for string in strings {
            for pattern in forbidden {
                XCTAssertNil(string.range(of: pattern, options: [.regularExpression, .caseInsensitive]),
                             "\u{201C}\(string)\u{201D} matches \(pattern)", file: file, line: line)
            }
        }
    }

    private func everyState() throws -> [PerriAutoStateWire?] {
        let names = try PerriGoldenFiles.frames(at: PerriAutoGoldens.states).keys
            .filter { $0 != "error_not_operator_app" }.sorted()
        var states: [PerriAutoStateWire?] = [nil]
        for name in names {
            states.append(try golden(name))
            states.append(try golden(name) { $0["posts_since_armed"] = 10_000 })
        }
        states.append(try golden("on") { $0["state"] = "hibernating" })
        return states
    }

    func testNoStateLineSpeaksOfALimit() throws {
        let notices: [PerriAutoNotice?] = [nil, .rulesChanged, .couldNotTurnOn, .couldNotTurnOff, .unavailable,
                                           .updateNostromo]
        var strings: [String] = []
        for state in try everyState() {
            for notice in notices {
                for (supported, offline) in [(true, false), (false, true), (false, false)] {
                    for now in [armedDay, dueDay] {
                        let m = model(state, notice: notice, supported: supported, offline: offline, now: now)
                        strings += [m.headline, m.detailLine, m.bannerLine, m.noticeLine].compactMap { $0 }
                        strings += m.buttons.map(\.title)
                    }
                }
            }
        }
        assertNoLimitWords(strings)
    }

    func testNeitherTheRulesNorTheSheetSpeaksOfALimit() throws {
        _ = NSApplication.shared
        var strings: [String] = []
        let rules = try XCTUnwrap(PerriAutoRules.rules(for: 1))
        for egress in [PerriAutoHostEgress.personal, .work, .standalone, .unknown] {
            strings += rules.macLines(account: "octocat", hostEgress: egress)
        }
        let states = [try golden("off"), try golden("off_by_device"), try golden("off") { $0["rules_version"] = 2 }]
        for state in states {
            let sheet = PerriAutoModeSheet(state: state, host: "kobe", gate: PersonGate(), onTurnOn: { _, _ in })
            strings += sheet.texts
        }
        assertNoLimitWords(strings)
    }

    func testNoRecentLineSpeaksOfALimit() throws {
        var rows = try PerriAutoGoldens.goldenRows()
        let skipped = try XCTUnwrap(rows.first { $0["event"] as? String == "skipped" })
        for reason in skipReasons {
            var row = skipped
            row["reason"] = reason
            rows.append(row)
        }
        let strings = try rows.map {
            PerriAutoLogLine(try PerriAutoGoldens.row($0), now: endedDay, timeZone: utc).words
        }
        assertNoLimitWords(strings)
    }
}
