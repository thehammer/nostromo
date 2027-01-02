// NostromoKit — ChangesPresentationTests.swift
//
// What the Changes tab on an iPhone or iPad says: the Mac's groups and words, read only, plus what only a
// phone needs to say (which Mac, how old, what is missing and why).

import XCTest
@testable import NostromoKit

private typealias F = ChangesFixtures
private typealias P = AuthoredPrsPresentation

final class ChangesPresentationTests: XCTestCase {

    private func screen(_ sources: [ChangesSource], linkLive: Bool = true, primarySupported: Bool = true,
                        look: ChangesLook? = nil, now: Date = ChangesFixtures.now,
                        timeZone: TimeZone = ChangesFixtures.chicago) -> ChangesScreenModel {
        ChangesPresentation.screen(sources: sources, linkLive: linkLive, primarySupported: primarySupported,
                                   look: look, now: now, timeZone: timeZone)
    }

    private func rows(_ model: ChangesScreenModel) -> [ChangesRowModel] { model.groups.flatMap(\.rows) }

    private func onlyRow(_ sources: [ChangesSource], timeZone: TimeZone = ChangesFixtures.chicago,
                         file: StaticString = #filePath, line: UInt = #line) throws -> ChangesRowModel {
        let all = rows(screen(sources, timeZone: timeZone))
        XCTAssertEqual(all.count, 1, file: file, line: line)
        return try XCTUnwrap(all.first, file: file, line: line)
    }

    /// A healthy paired Mac with one PR, so that notes about other Macs are not swallowed by an empty state.
    private var healthy: ChangesSource { F.mac(rows: [F.row(1)]) }

    // MARK: - The same list as the Mac (CH2-2)

    private let fixtureNow = ChangesFixtures.at("2026-11-14T12:00:00Z")

    private func fixture(_ name: String) throws -> Data {
        var url = URL(fileURLWithPath: "\(#filePath)")
        for _ in 0..<5 { url.deleteLastPathComponent() }
        return try Data(contentsOf: url.appendingPathComponent("tests/fixtures/authored_prs/\(name)"))
    }

    func testThePhoneShowsTheSameGroupsRowsBadgesAndReviewLinesAsTheMac() throws {
        let full = try JSONDecoder().decode([AuthoredPr].self, from: try fixture("changes-full-rows.json"))
        let deviceRows = try XCTUnwrap(String(data: try fixture("changes-device-rows.json"), encoding: .utf8))
        let frame = #"{"type":"changes_device_state","gate":"open","token":"ok","checked_at":"2026-11-14T11:59:00Z","rows":"#
            + deviceRows + "}"
        guard case .changesDeviceState(let state) = ServerMsg.decodeHosted(from: Data(frame.utf8)).msg else {
            return XCTFail("the fixture rows did not decode as a frame")
        }
        let paired = ChangesSource(name: "This Mac", routeHost: nil, isWork: false, connected: true, state: state)

        let mac = P.groups(full, now: fixtureNow, timeZone: F.chicago, perri: true, merge: true, mergeQueue: true,
                           markHandled: true)
        let phone = screen([paired], now: fixtureNow).groups

        XCTAssertEqual(phone.map(\.title), mac.map(\.title))
        XCTAssertEqual(phone.map(\.group), mac.map(\.group))
        XCTAssertEqual(phone.map(\.countText), mac.map(\.countText))
        XCTAssertEqual(phone.map(\.accessibilityLabel), mac.map(\.accessibilityLabel))
        XCTAssertEqual(phone.map { $0.rows.map(\.row.id) }, mac.map { $0.rows.map(\.id) })

        let macRows = mac.flatMap(\.rows)
        let phoneRows = phone.flatMap(\.rows).map(\.row)
        XCTAssertEqual(macRows.count, 6)
        XCTAssertEqual(phoneRows.count, macRows.count)
        var namesWithheld = 0
        for (expected, got) in zip(macRows, phoneRows) {
            XCTAssertEqual(got.perriBadge?.kind, expected.perriBadge?.kind, expected.id)
            XCTAssertEqual(got.perriBadge?.text, expected.perriBadge?.text, expected.id)
            XCTAssertEqual(got.perriBadge?.accessibilityLabel, expected.perriBadge?.accessibilityLabel, expected.id)
            XCTAssertEqual(got.perriBadge?.isMuted, expected.perriBadge?.isMuted, expected.id)
            XCTAssertEqual(got.conflictsBadge?.text, expected.conflictsBadge?.text, expected.id)
            XCTAssertEqual(got.conflictsBadge?.accessibilityLabel, expected.conflictsBadge?.accessibilityLabel,
                           expected.id)
            // The daemon does not send a phone the name of a session it may not read, so "handled by
            // <name>" reads "handled by a focus" there. Everything else in the line is the same.
            var line = expected.reviewLine
            if line.contains("handled by Secret") {
                namesWithheld += 1
                line = line.replacingOccurrences(of: "handled by Secret", with: "handled by a focus")
            }
            XCTAssertEqual(got.reviewLine, line, expected.id)
        }
        XCTAssertEqual(namesWithheld, 1, "the fixtures no longer have the withheld name this allows for")
    }

    func testAReadyRowSaysWhyItCannotBeMergedAsOnTheMacButOffersNoButton() throws {
        let row = F.row(1, group: .ready, review: .approved, head: "a1b2c3d4")
        let shown = try onlyRow([F.mac(rows: [row])]).row
        let mac = P.row(row.pr, now: F.now, perri: true, merge: true, mergeQueue: true, markHandled: true)

        XCTAssertNotNil(mac.mergeButton?.reason, "the case needs a row the Mac gives a reason for")
        XCTAssertEqual(shown.reviewLine, mac.reviewLine)
        XCTAssertNil(shown.mergeButton)
    }

    func testNothingOnARowCanActOnThePR() throws {
        let ready = F.row(1, group: .ready, review: .approved, head: "a1b2c3d4",
                          perri: AuthoredPrPerri(verdict: .approved, by: "perri:review-1", forCurrentHead: true))
        let failing = F.row(2, group: .needsYou, checks: .failing, owner: F.owner("cody-1"))

        let shown = rows(screen([F.mac(rows: [ready, failing])])).map(\.row)

        XCTAssertEqual(shown.count, 2)
        XCTAssertTrue(shown.allSatisfy { $0.mergeButton == nil && $0.tellButton == nil && $0.markHandledButton == nil })
    }

    func testEveryRowOfAGroupIsShown() {
        let many = (1...40).map { F.row($0) }

        XCTAssertEqual(rows(screen([F.mac(rows: many)])).count, 40)
    }

    func testAMergedRowLeavesAfterTheMacsLingerTime() {
        let fresh = F.row(1, lifecycle: .merged, endedAt: F.ago(30))
        let gone = F.row(2, lifecycle: .merged, endedAt: F.ago(90))
        let closed = F.row(3, lifecycle: .closed, endedAt: F.ago(90))

        XCTAssertEqual(rows(screen([F.mac(rows: [fresh, gone, closed])])).map(\.row.number), [1])
    }

    // MARK: - A row

    func testTheOnlyLinkARowOpensIsThePRsOwnGitHubPage() throws {
        XCTAssertEqual(try onlyRow([F.mac(rows: [F.row(1)])]).url,
                       URL(string: "https://github.com/example-org/app/pull/1"))
        for bad in ["https://example.com/example-org/app/pull/1", "https://github.com/example-org/app/pull/2",
                    "javascript:alert(1)", ""] {
            XCTAssertNil(try onlyRow([F.mac(rows: [F.row(1, url: bad)])]).url, bad)
        }
    }

    func testARowInTheMergeQueueSaysSoAndWhere() throws {
        func queueText(_ queue: AuthoredPrQueue?) throws -> String? {
            try onlyRow([F.mac(rows: [F.row(1, group: .ready, queue: queue)])]).queueText
        }

        XCTAssertEqual(try queueText(AuthoredPrQueue(state: .queued)), "In merge queue")
        XCTAssertEqual(try queueText(AuthoredPrQueue(state: .queued, position: 2)), "In merge queue (2)")
        XCTAssertNil(try queueText(nil))
    }

    // MARK: Last known

    private func lastKnown(checkedAt: Date?, timeZone: TimeZone = ChangesFixtures.chicago) throws -> String? {
        try onlyRow([F.mac("attic", rows: [F.row(1)], connected: false, checkedAt: checkedAt)],
                    timeZone: timeZone).lastKnownText
    }

    func testARowNoConnectedMacHoldsSaysWhenItWasLastChecked() throws {
        let checked = F.at("2026-11-14T21:12:00Z")

        XCTAssertEqual(try lastKnown(checkedAt: checked), "Last known · checked 3:12 pm")
        XCTAssertEqual(try lastKnown(checkedAt: checked, timeZone: F.utc), "Last known · checked 9:12 pm")
        XCTAssertEqual(try lastKnown(checkedAt: F.ago(11 * 3600 + 59 * 60)), "Last known · checked 4:01 am")
    }

    func testAnOldCheckIsSaidAsAnAge() throws {
        XCTAssertEqual(try lastKnown(checkedAt: F.ago(2 * 86400)), "Last known · checked 2d ago")
        let thirteen = try XCTUnwrap(try lastKnown(checkedAt: F.ago(13 * 3600)))
        XCTAssertTrue(thirteen.hasSuffix("h ago"), thirteen)
    }

    func testAnAwayMacThatNeverCheckedSaysOnlyLastKnown() throws {
        XCTAssertEqual(try lastKnown(checkedAt: nil), "Last known")
    }

    func testARowAConnectedMacHoldsSaysNothingAboutLastKnown() throws {
        XCTAssertNil(try onlyRow([F.mac(rows: [F.row(1)], checkedAt: F.ago(2 * 86400))]).lastKnownText)
    }

    // MARK: Owner

    func testTheOwnerIsWordedAsOnTheMac() throws {
        let row = try onlyRow([F.mac(rows: [F.row(1, owner: F.owner("blog-1"))])])

        XCTAssertEqual(row.ownerText, "Linked to Blog focus")
        XCTAssertEqual(row.ownerText, row.row.ownerText)
    }

    func testAnOwnerThatCannotBeNamedIsSaidByItsMacAndNeverAsUnknown() throws {
        let mine = try onlyRow([F.mac(rows: [F.row(1, ownedHidden: true)])])
        XCTAssertEqual(mine.ownerText, "In a session on This Mac")
        XCTAssertNil(mine.ownerTarget)
        XCTAssertFalse(mine.accessibilityLabel.lowercased().contains("owner unknown"), mine.accessibilityLabel)
        XCTAssertTrue(mine.accessibilityLabel.contains("Change number 1"), mine.accessibilityLabel)

        let borrowed = try onlyRow([F.mac(rows: [F.row(1)], checkedAt: F.ago(10)),
                                    F.mac("attic", rows: [F.row(1, ownedHidden: true)], checkedAt: F.ago(100))])
        XCTAssertEqual(borrowed.ownerText, "In a session on attic")
    }

    func testAKnownOwnerCanBeOpenedOnTheMacItLivesOn() throws {
        let mine = try onlyRow([F.mac(rows: [F.row(1, owner: F.owner("blog-1"))])])
        XCTAssertNil(try XCTUnwrap(mine.ownerTarget).host)
        XCTAssertEqual(mine.ownerTarget?.tag, "blog-1")

        let theirs = try onlyRow([F.mac("attic", rows: [F.row(1, owner: F.owner("blog-1"))])])
        XCTAssertEqual(theirs.ownerTarget?.host, "attic")
        XCTAssertEqual(theirs.ownerTarget?.tag, "blog-1")

        let borrowed = try onlyRow([F.mac(rows: [F.row(1)], checkedAt: F.ago(10)),
                                    F.mac("attic", rows: [F.row(1, owner: F.owner("blog-1"))], checkedAt: F.ago(100))])
        XCTAssertEqual(borrowed.ownerTarget?.host, "attic")
    }

    func testThereIsNothingToOpenWithoutOneSessionTheSessionsListShows() throws {
        let cases: [(String, AuthoredPrOwner)] = [
            ("unknown", .unknown),
            ("no tag", AuthoredPrOwner(kind: .motherJob, name: "Cody")),
            ("empty tag", F.owner("")),
            ("ambiguous", F.owner("blog-1", kind: .ambiguous)),
            ("a built-in focus", F.owner("perri")),
            ("another built-in focus", F.owner("mother")),
        ]
        for (why, owner) in cases {
            XCTAssertNil(try onlyRow([F.mac(rows: [F.row(1, owner: owner)])]).ownerTarget, why)
        }
    }

    func testVoiceOverHearsTheMacsSentenceAndThenTheQueueAndLastKnown() throws {
        let row = try onlyRow([F.mac("attic", rows: [F.row(1, group: .ready, owner: F.owner("blog-1"),
                                                           queue: AuthoredPrQueue(state: .queued, position: 2))],
                                     connected: false, checkedAt: F.at("2026-11-14T21:12:00Z"))])

        XCTAssertTrue(row.accessibilityLabel.contains(row.row.accessibilityLabel), row.accessibilityLabel)
        XCTAssertTrue(row.accessibilityLabel.contains("In merge queue (2)"), row.accessibilityLabel)
        XCTAssertTrue(row.accessibilityLabel.contains("Last known · checked 3:12 pm"), row.accessibilityLabel)
    }

    // MARK: - Notes

    func testAHealthyListHasNoNotes() {
        XCTAssertEqual(screen([healthy, F.mac("attic")]).notes, [])
    }

    func testAWorkMacSaysItsPRsStayThereConnectedOrNot() {
        let work: [ChangesSource] = [
            F.mac("office", isWork: true, gate: .staysOnHost),
            F.mac("office", connected: false, gate: .staysOnHost),
            F.silent("office", connected: false, isWork: true),
            F.silent("office", isWork: true),
        ]
        for source in work {
            XCTAssertEqual(screen([healthy, source]).notes, ["PRs on office stay there"])
        }
    }

    func testWhatAPersonalMacLeavesOutIsSaid() {
        let cases: [(ChangesSource, String)] = [
            (F.mac("attic", gate: .off), "The PR list is off on attic"),
            (F.mac("attic", withheld: 3), "3 more on attic"),
            (F.mac("attic", truncated: true), "attic has more PRs than it sent"),
            (F.mac("attic", token: .missing), "Sign in to GitHub on attic to see its PRs"),
            (F.mac("attic", poll: ChangesPoll(state: .rateLimited, until: F.at("2026-11-14T21:40:00Z"))),
             "attic: GitHub rate limit low, resumes 3:40 pm"),
            (F.mac("attic", poll: ChangesPoll(state: .rateLimited)), "attic: GitHub rate limit low"),
            (F.mac("attic", poll: ChangesPoll(state: .failing)), "attic couldn't reach GitHub"),
            (F.mac("attic", checkedAt: nil), "attic has not checked yet"),
            (F.mac("attic", checkedAt: nil, poll: ChangesPoll(state: .failing)), "attic couldn't reach GitHub"),
            (F.mac("attic", gate: .unknown), "attic needs updating to show PRs here"),
            (F.silent("attic"), "attic needs updating to show PRs here"),
        ]
        for (source, note) in cases {
            XCTAssertEqual(screen([healthy, source]).notes, [note], note)
        }
    }

    func testAWithheldCountIsNeverCalledNoOpenPRs() {
        XCTAssertNil(screen([F.mac(withheld: 2)]).empty)
    }

    func testNotesShowWithNoRowsToo() {
        let model = screen([F.mac(withheld: 2)])

        XCTAssertEqual(model.groups, [])
        XCTAssertEqual(model.notes, ["2 more on This Mac"])
    }

    func testAnAwayPersonalMacWithNoFrameIsNotToldToUpdate() {
        XCTAssertEqual(screen([healthy, F.silent("attic", connected: false)]).notes, [])
    }

    func testAnOldPairedMacIsTheOneToldToUpdate() {
        let model = screen([F.mac("attic", rows: [F.row(1)]), F.silent("This Mac"), F.silent("den")],
                           primarySupported: false)

        XCTAssertEqual(model.notes, ["This Mac needs updating to show PRs here"])
    }

    func testAnUpToDatePairedMacWithNoFrameYetHasNotChecked() {
        let model = screen([F.silent("This Mac"), F.mac("attic", rows: [F.row(1)])])

        XCTAssertEqual(model.notes, ["This Mac has not checked yet"])
    }

    // MARK: - Empty

    private func assertEmpty(_ model: ChangesScreenModel, _ empty: ChangesEmpty, _ message: String,
                             file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertEqual(model.groups, [], file: file, line: line)
        XCTAssertEqual(model.empty, empty, file: file, line: line)
        XCTAssertEqual(model.empty?.message, message, file: file, line: line)
        XCTAssertFalse(model.notes.contains(message), "said twice", file: file, line: line)
    }

    func testAListWithRowsHasNoEmptyState() {
        XCTAssertNil(screen([healthy]).empty)
        XCTAssertNil(screen([healthy], linkLive: false).empty)
    }

    func testWithoutALinkItSaysNotConnected() {
        assertEmpty(screen([F.mac(connected: false)], linkLive: false, primarySupported: false),
                    .notConnected, "Not connected to your Mac")
    }

    func testAnOldPairedMacNeedsUpdating() {
        assertEmpty(screen([F.silent("This Mac")], primarySupported: false),
                    .needsUpdate("This Mac"), "This Mac needs updating to show PRs here")
    }

    func testWithOnlyWorkMacsTheirPRsStayThere() {
        assertEmpty(screen([F.mac(gate: .staysOnHost)]),
                    .staysOnHost(["This Mac"]), "PRs on This Mac stay there")
        assertEmpty(screen([F.mac(gate: .off), F.silent("office", isWork: true), F.silent("lab", isWork: true)]),
                    .staysOnHost(["lab", "office"]), "PRs on lab, office stay there")
    }

    func testWithTheListOffEverywhereItSaysSo() {
        assertEmpty(screen([F.mac(gate: .off)]), .listOff(["This Mac"]), "The PR list is off on This Mac")
    }

    func testWithNoMacToAskItSaysNotConnected() {
        assertEmpty(screen([]), .notConnected, "Not connected to your Mac")
    }

    func testAMissingSignInComesBeforeAnythingElseAboutAMacThatTakesPart() {
        assertEmpty(screen([F.silent("den"), F.mac(checkedAt: nil, token: .missing)]),
                    .signInMissing("This Mac"), "Sign in to GitHub on This Mac to see its PRs")
    }

    func testAMacNeedingAnUpdateMeansTheListIsNotKnownToBeEmpty() {
        assertEmpty(screen([F.mac(), F.silent("attic")]),
                    .needsUpdate("attic"), "attic needs updating to show PRs here")
        assertEmpty(screen([F.mac(checkedAt: nil), F.silent("attic")]),
                    .needsUpdate("attic"), "attic needs updating to show PRs here")
    }

    func testAMacThatHasNotCheckedMeansTheListIsNotKnownToBeEmpty() {
        assertEmpty(screen([F.mac(), F.mac("attic", checkedAt: nil)]),
                    .notChecked("attic"), "attic has not checked yet")
        assertEmpty(screen([F.silent("This Mac")]), .notChecked("This Mac"), "This Mac has not checked yet")
    }

    func testNoOpenPRsOnlyWhenEveryMacThatTakesPartHasChecked() {
        assertEmpty(screen([F.mac(), F.mac("attic")]), .noOpenPrs, "No open PRs")
        assertEmpty(screen([F.mac(), F.silent("attic", connected: false)]), .noOpenPrs, "No open PRs")
    }

    func testAWorkMacBesideAnEmptyPersonalOneIsNotedUnderNoOpenPRs() {
        let model = screen([F.mac(), F.mac("office", isWork: true, gate: .staysOnHost)])

        assertEmpty(model, .noOpenPrs, "No open PRs")
        XCTAssertEqual(model.notes, ["PRs on office stay there"])
    }

    // MARK: - Checked line and the look in flight

    func testTheCheckedLineIsAsOldAsTheOldestMacInTheList() {
        func line(_ seconds: TimeInterval) -> String? {
            screen([F.mac(checkedAt: F.ago(5)), F.mac("attic", checkedAt: F.ago(seconds))]).checkedLine
        }

        XCTAssertEqual(line(40), "Checked 40 s ago")
        XCTAssertEqual(line(5 * 60 + 10), "Checked 5 min ago")
        XCTAssertEqual(line(2 * 3600 + 60), "Checked 2 h ago")
        XCTAssertEqual(line(26 * 3600), "Checked 26 h ago")
    }

    func testAwayWorkAndOffMacsDoNotAgeTheCheckedLine() {
        let model = screen([F.mac(checkedAt: F.ago(40)),
                            F.mac("attic", connected: false, checkedAt: F.ago(9000)),
                            F.mac("office", isWork: true, checkedAt: F.ago(9000)),
                            F.mac("den", gate: .off, checkedAt: F.ago(9000))])

        XCTAssertEqual(model.checkedLine, "Checked 40 s ago")
    }

    func testThereIsNoCheckedLineWhenNothingWasChecked() {
        XCTAssertNil(screen([F.mac(checkedAt: nil)]).checkedLine)
        XCTAssertNil(screen([F.mac("attic", connected: false)]).checkedLine)
    }

    private let checking = "Checking…"

    /// The screen 5 s after a look began, when the paired Mac last checked 60 s before it did.
    private func look(_ source: ChangesSource, after seconds: TimeInterval = 5,
                      baseline: [String: Date] = [:]) -> String? {
        let started = F.ago(seconds)
        return screen([source], look: ChangesLook(startedAt: started, baseline: baseline)).checkedLine
    }

    private let stale = ChangesFixtures.ago(65)

    func testALookShowsCheckingUntilTheMacsCheckMoves() {
        XCTAssertEqual(look(F.mac(checkedAt: stale), baseline: ["This Mac": stale]), checking)
        XCTAssertEqual(look(F.mac(checkedAt: stale)), checking)
        XCTAssertEqual(look(F.mac(checkedAt: F.ago(2)), baseline: ["This Mac": stale]), "Checked 2 s ago")
        XCTAssertEqual(look(F.mac(checkedAt: nil)), checking)
        XCTAssertEqual(look(F.silent("This Mac")), checking)
    }

    func testALookGivesUpAfterThirtySeconds() {
        XCTAssertEqual(look(F.mac(checkedAt: F.ago(90)), after: 29), checking)
        XCTAssertEqual(look(F.mac(checkedAt: F.ago(90)), after: 30), "Checked 1 min ago")
    }

    func testAListCheckedJustBeforeTheLookIsNotBeingCheckedAgain() {
        XCTAssertEqual(look(F.mac(checkedAt: F.ago(5 + 15)), baseline: ["This Mac": F.ago(20)]), "Checked 20 s ago")
        XCTAssertEqual(look(F.mac(checkedAt: F.ago(5 + 16)), baseline: ["This Mac": F.ago(21)]), checking)
    }

    func testAMacThatCannotAnswerALookIsNotShownAsChecking() {
        let cases: [(String, ChangesSource)] = [
            ("not signed in", F.mac(checkedAt: stale, token: .missing)),
            ("rate limited", F.mac(checkedAt: stale, poll: ChangesPoll(state: .rateLimited))),
            ("failing", F.mac(checkedAt: stale, poll: ChangesPoll(state: .failing))),
            ("away", F.mac("attic", connected: false, checkedAt: stale)),
            ("work", F.mac("office", isWork: true, checkedAt: stale)),
            ("off", F.mac(gate: .off, checkedAt: stale)),
            ("a satellite that sent nothing", F.silent("attic")),
        ]
        for (why, source) in cases {
            XCTAssertNotEqual(look(source), checking, why)
        }
    }
}
