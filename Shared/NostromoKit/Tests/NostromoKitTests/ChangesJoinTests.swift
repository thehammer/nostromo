// NostromoKit — ChangesJoinTests.swift
//
// Several Macs each send their own list; the phone shows one. One row per PR, from the Mac that knows
// best, with what another Mac can truthfully add (Perri's verdict on the same head, the owner).

import XCTest
@testable import NostromoKit

private typealias F = ChangesFixtures

final class ChangesJoinTests: XCTestCase {

    private func only(_ sources: [ChangesSource], file: StaticString = #filePath,
                      line: UInt = #line) throws -> ChangesJoinedRow {
        let rows = ChangesJoin.rows(sources)
        XCTAssertEqual(rows.count, 1, file: file, line: line)
        return try XCTUnwrap(rows.first, file: file, line: line)
    }

    private func numbers(_ sources: [ChangesSource]) -> [Int] { ChangesJoin.rows(sources).map(\.pr.number) }

    private func verdict(_ verdict: AuthoredPrPerriVerdict = .approved, ago: TimeInterval = 600,
                         current: Bool = true) -> AuthoredPrPerri {
        AuthoredPrPerri(verdict: verdict, at: F.ago(ago), by: "perri:review-1", forCurrentHead: current)
    }

    // MARK: - One row per PR

    func testThePRTwoMacsHoldIsOneRowWhateverTheCaseOfItsRepo() throws {
        _ = try only([F.mac(rows: [F.row(7, repo: "example-org/app")]),
                      F.mac("attic", rows: [F.row(7, repo: "Example-Org/App")])])
    }

    func testDifferentNumbersOrReposStaySeparate() {
        let rows = ChangesJoin.rows([F.mac(rows: [F.row(7), F.row(7, repo: "example-org/tools")]),
                                     F.mac("attic", rows: [F.row(8)])])

        XCTAssertEqual(rows.count, 3)
    }

    func testOnlyAnOpenPersonalMacContributesRows() {
        let sources = [
            F.mac("office", rows: [F.row(1)], isWork: true),
            F.mac("lab", rows: [F.row(2)], gate: .staysOnHost),
            F.mac("den", rows: [F.row(3)], gate: .off),
            F.mac("barn", rows: [F.row(4)], gate: .unknown),
            F.silent("shed"),
        ]

        XCTAssertEqual(ChangesJoin.rows(sources), [])
    }

    // MARK: - Which Mac's row is shown

    func testAConnectedMacsRowBeatsAnAwayOneThatCheckedLater() throws {
        let row = try only([F.mac("attic", rows: [F.row(1, title: "away")], connected: false, checkedAt: F.ago(10)),
                            F.mac("den", rows: [F.row(1, title: "here")], checkedAt: F.ago(500))])

        XCTAssertEqual(row.pr.title, "here")
        XCTAssertEqual(row.checkedAt, F.ago(500))
        XCTAssertFalse(row.isLastKnown)
    }

    func testTheNewestCheckWinsAndNoCheckIsTheOldest() throws {
        let row = try only([F.mac("attic", rows: [F.row(1, title: "never")], checkedAt: nil),
                            F.mac("den", rows: [F.row(1, title: "old")], checkedAt: F.ago(500)),
                            F.mac("shed", rows: [F.row(1, title: "new")], checkedAt: F.ago(20))])

        XCTAssertEqual(row.pr.title, "new")
    }

    func testATieGoesToTheFirstNameWhateverTheOrderOfTheMacs() {
        let sources = [F.mac("den", rows: [F.row(1, title: "den's")]),
                       F.mac("attic", rows: [F.row(1, title: "attic's")]),
                       F.mac("shed", rows: [F.row(1, title: "shed's")])]

        XCTAssertEqual(ChangesJoin.rows(sources).map(\.pr.title), ["attic's"])
        XCTAssertEqual(ChangesJoin.rows(sources.reversed()), ChangesJoin.rows(sources))
    }

    func testWhetherAPRIsStillOpenComesFromTheNewestCheckEvenIfThatMacIsAway() throws {
        let row = try only([
            F.mac("attic", rows: [F.row(1, lifecycle: .merged, endedAt: F.ago(30))], connected: false,
                  checkedAt: F.ago(20)),
            F.mac(rows: [F.row(1)], checkedAt: F.ago(500)),
        ])

        XCTAssertEqual(row.pr.lifecycle, .merged)
    }

    // MARK: - Perri's badge

    func testTheNewestCurrentVerdictOnTheSameHeadIsBorrowed() throws {
        let row = try only([
            F.mac(rows: [F.row(1, head: "a1b2c3d4")], checkedAt: F.ago(10)),
            F.mac("attic", rows: [F.row(1, head: "a1b2c3d4", perri: verdict(.approved, ago: 900))],
                  checkedAt: F.ago(100)),
            F.mac("den", rows: [F.row(1, head: "a1b2c3d4", perri: verdict(.changesRequested, ago: 60))],
                  checkedAt: F.ago(200)),
        ])

        XCTAssertEqual(row.pr.perri?.verdict, .changesRequested)
    }

    func testAVerdictForAnotherHeadIsNeverBorrowed() throws {
        let row = try only([F.mac(rows: [F.row(1, head: "a1b2c3d4")], checkedAt: F.ago(10)),
                            F.mac("attic", rows: [F.row(1, head: "0badf00d", perri: verdict())], checkedAt: F.ago(100))])

        XCTAssertNil(row.pr.perri)
    }

    func testRowsWithoutAHeadLendNothing() throws {
        let row = try only([F.mac(rows: [F.row(1)], checkedAt: F.ago(10)),
                            F.mac("attic", rows: [F.row(1, perri: verdict())], checkedAt: F.ago(100))])

        XCTAssertNil(row.pr.perri)
    }

    func testAnOlderVersionsVerdictIsNotBorrowedAndTheShownRowKeepsItsOwn() throws {
        let row = try only([
            F.mac(rows: [F.row(1, head: "a1b2c3d4", perri: verdict(.comment, ago: 900, current: false))],
                  checkedAt: F.ago(10)),
            F.mac("attic", rows: [F.row(1, head: "a1b2c3d4", perri: verdict(.approved, ago: 60, current: false))],
                  checkedAt: F.ago(100)),
        ])

        XCTAssertEqual(row.pr.perri?.verdict, .comment)
    }

    // MARK: - Owner

    func testAnOwnerOnlyAnotherMacKnowsIsShownAsThatMacs() throws {
        let row = try only([F.mac(rows: [F.row(1)], checkedAt: F.ago(10)),
                            F.mac("attic", rows: [F.row(1, owner: F.owner("cody-1"))], checkedAt: F.ago(100))])

        XCTAssertEqual(row.pr.owner.tag, "cody-1")
        XCTAssertEqual(row.ownerHost, "attic")
        XCTAssertEqual(row.ownerHostName, "attic")
        XCTAssertEqual(row.checkedAt, F.ago(10), "the row is still the base Mac's")
    }

    func testTheShownRowsOwnOwnerIsKept() throws {
        let row = try only([F.mac(rows: [F.row(1, owner: F.owner("mine-1"))], checkedAt: F.ago(10)),
                            F.mac("attic", rows: [F.row(1, owner: F.owner("cody-1"))], checkedAt: F.ago(100))])

        XCTAssertEqual(row.pr.owner.tag, "mine-1")
        XCTAssertNil(row.ownerHost)
        XCTAssertEqual(row.ownerHostName, "This Mac")
    }

    func testAnOwnerThisPhoneMayOpenBeatsOneItMayNotBeToldAbout() throws {
        let row = try only([F.mac(rows: [F.row(1)], checkedAt: F.ago(10)),
                            F.mac("attic", rows: [F.row(1, ownedHidden: true)], checkedAt: F.ago(20)),
                            F.mac("den", rows: [F.row(1, owner: F.owner("cody-1"))], checkedAt: F.ago(300))])

        XCTAssertEqual(row.pr.owner.tag, "cody-1")
        XCTAssertFalse(row.ownedHidden)
        XCTAssertEqual(row.ownerHost, "den")
    }

    func testASessionThatCannotBeNamedStillCountsAsAnOwnerOnItsMac() throws {
        let row = try only([F.mac(rows: [F.row(1)], checkedAt: F.ago(10)),
                            F.mac("attic", rows: [F.row(1, ownedHidden: true)], checkedAt: F.ago(100))])

        XCTAssertTrue(row.ownedHidden)
        XCTAssertEqual(row.ownerHost, "attic")
        XCTAssertEqual(row.ownerHostName, "attic")
    }

    func testAHiddenOwnerOnTheShownRowIsNotReplacedByAnotherMacs() throws {
        let row = try only([F.mac(rows: [F.row(1, ownedHidden: true)], checkedAt: F.ago(10)),
                            F.mac("attic", rows: [F.row(1, owner: F.owner("cody-1"))], checkedAt: F.ago(100))])

        XCTAssertTrue(row.ownedHidden)
        XCTAssertNil(row.pr.owner.tag)
        XCTAssertEqual(row.ownerHostName, "This Mac")
    }

    // MARK: - Last known

    func testAPRNoConnectedMacHoldsIsLastKnown() throws {
        let row = try only([F.mac("attic", rows: [F.row(1)], connected: false)])

        XCTAssertTrue(row.isLastKnown)
    }

    /// An away Mac still lists PR 1; a connected Mac lists PR 2 of the same repo and not PR 1.
    private func awayAndLive(awayChecked: Date? = ChangesFixtures.ago(900), liveRepo: String = "example-org/app",
                             liveChecked: Date? = ChangesFixtures.ago(30), isWork: Bool = false,
                             gate: ChangesGate = .open, truncated: Bool = false,
                             token: ChangesTokenState? = .ok, connected: Bool = true) -> [ChangesSource] {
        [F.mac("attic", rows: [F.row(1)], connected: false, checkedAt: awayChecked),
         F.mac(rows: [F.row(2, repo: liveRepo)], connected: connected, isWork: isWork, gate: gate,
               checkedAt: liveChecked, truncated: truncated, token: token)]
    }

    func testAnAwayRowIsDroppedWhenAFresherConnectedListOfThatRepoNoLongerHasIt() {
        XCTAssertEqual(numbers(awayAndLive()), [2])
        XCTAssertEqual(numbers(awayAndLive(liveRepo: "Example-Org/APP")), [2])
        XCTAssertEqual(numbers(awayAndLive(awayChecked: nil)), [2])
    }

    func testAnAwayRowStaysWhenNoConnectedListCanSayItIsGone() {
        let cases: [(String, [ChangesSource])] = [
            ("that list shows nothing of this repo", awayAndLive(liveRepo: "example-org/tools")),
            ("it was checked before the away one", awayAndLive(liveChecked: F.ago(1200))),
            ("it was never checked", awayAndLive(liveChecked: nil)),
            ("it was cut short", awayAndLive(truncated: true)),
            ("it is not signed in", awayAndLive(token: .missing)),
            ("it is away too", awayAndLive(connected: false)),
        ]
        for (why, sources) in cases {
            XCTAssertTrue(numbers(sources).contains(1), why)
        }
        XCTAssertEqual(numbers(awayAndLive(isWork: true)), [1], "a work Mac says nothing")
        XCTAssertEqual(numbers(awayAndLive(gate: .off)), [1], "a Mac with the list off says nothing")
    }

    func testTheConnectedListMustBeNewerThanEveryAwayHolder() {
        let sources = awayAndLive() + [F.mac("den", rows: [F.row(1)], connected: false, checkedAt: F.ago(5))]

        XCTAssertTrue(numbers(sources).contains(1))
    }

    // MARK: - Order

    func testOneMacsOrderIsKeptAsItSentIt() {
        let mine = F.mac(rows: [F.row(3, group: .draft, updatedAt: F.ago(900)),
                                F.row(1, group: .waiting, updatedAt: F.ago(800)),
                                F.row(2, group: .waiting, updatedAt: F.ago(10))])

        XCTAssertEqual(numbers([mine, F.mac("attic")]), [3, 1, 2])
    }

    func testSeveralMacsRowsAreSortedByGroupThenNewestThenRepoThenNumber() {
        let old = F.ago(900), new = F.ago(100)
        let sources = [
            F.mac(rows: [F.row(1, group: .draft, updatedAt: new), F.row(5, updatedAt: old)]),
            F.mac("attic", rows: [F.row(2, repo: "example-org/zeta", updatedAt: old), F.row(4, updatedAt: old),
                                  F.row(3, updatedAt: new), F.row(9, group: .needsYou, updatedAt: old),
                                  F.row(8, group: .ready, updatedAt: old)]),
        ]

        XCTAssertEqual(numbers(sources), [9, 8, 3, 4, 5, 2, 1])
    }
}
