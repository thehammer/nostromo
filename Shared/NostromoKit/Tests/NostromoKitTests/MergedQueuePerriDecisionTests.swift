// NostromoKit — MergedQueuePerriDecisionTests.swift
//
// Perri's open decisions in the merged queue: one row per decision (a batch is one), under Needs you,
// counted on the Queue badge only when this phone can post it, and never from a work Mac.

import XCTest
@testable import NostromoKit

final class MergedQueuePerriDecisionTests: XCTestCase {

    private let base = Date(timeIntervalSince1970: 1_795_000_000)

    private func item(_ id: String, canPostHere: Bool = true, offset: TimeInterval = 0) -> PerriDecisionQueueItem {
        PerriDecisionQueueItem(id: id, text: "web-app #\(id) · Perri recommends Approve", canPostHere: canPostHere,
                               offeredAt: base.addingTimeInterval(offset))
    }

    private func job(_ id: String, state: String = "running") -> MotherJob {
        MotherJob(id: id, state: state, title: "A title", repo: nil, branch: nil, createdAt: nil, question: nil,
                  crew: MotherCrewState(activity: nil), pausedReason: nil)
    }

    private func rows(_ decisions: [String: [PerriDecisionQueueItem]], jobs: [MotherJob] = [],
                      egress: [String: HostEgress] = ["mac-b": .personal, "air": .personal],
                      scope: HostScope? = nil) -> [MergedQueueRow] {
        MergedQueue.rows(primaryJobs: jobs, primarySessions: [], hostedJobs: [:], hostedSessions: [:],
                         egress: egress, primaryName: "Sendai", perriDecisions: decisions, scope: scope)
    }

    private func perri(_ rows: [MergedQueueRow]) -> [MergedQueueRow] { rows.filter { $0.kind == .perriDecision } }

    func testADecisionIsARowThatSaysItIsAnsweredHereWhenThisPhoneCanPostIt() throws {
        let row = try XCTUnwrap(rows(["mac-b": [item("1")]]).first)

        XCTAssertEqual(row.id, "mac-b|perri|1")
        XCTAssertEqual(row.kind, .perriDecision)
        XCTAssertEqual(row.perriDecisionId, "1")
        XCTAssertEqual(row.host, "mac-b")
        XCTAssertEqual(row.text, "web-app #1 · Perri recommends Approve")
        XCTAssertTrue(row.needsYou)
        XCTAssertEqual(row.footnote, ActCopy.answerHere)
        XCTAssertEqual(row.recency, base)
        XCTAssertEqual(row.listDate, base)
        XCTAssertFalse(row.isMetadataOnly)
    }

    func testADecisionThisPhoneCannotPostNamesItsMacAndDoesNotNeedYouHere() throws {
        let row = try XCTUnwrap(rows(["mac-b": [item("1", canPostHere: false)]]).first)

        XCTAssertFalse(row.needsYou)
        XCTAssertEqual(row.footnote, ReasonPhrases.answerOn(host: "mac-b"))
    }

    func testAWorkOrUnknownMacHasNoDecisionRows() {
        let decisions = ["kobe": [item("1")], "mystery": [item("2")], "mac-b": [item("3")]]

        let result = rows(decisions, egress: ["kobe": .work, "mac-b": .personal])

        XCTAssertEqual(perri(result).compactMap(\.perriDecisionId), ["3"])
        XCTAssertFalse(String(describing: result).contains("web-app #1"))
    }

    func testAScopeNarrowsTheDecisionRows() {
        let decisions = ["mac-b": [item("1")], "air": [item("2")]]

        XCTAssertEqual(perri(rows(decisions, scope: .host("air"))).compactMap(\.perriDecisionId), ["2"])
        XCTAssertTrue(perri(rows(decisions, scope: .work)).isEmpty)
    }

    func testRowsFromMoreThanOneMacCarryItsName() {
        let two = rows(["mac-b": [item("1")], "air": [item("2")]])
        XCTAssertEqual(Set(two.compactMap(\.hostBadge)), ["mac-b", "air"])

        let withPrimary = rows(["mac-b": [item("1")]], jobs: [job("p1")])
        XCTAssertEqual(Set(withPrimary.compactMap(\.hostBadge)), ["mac-b", "Sendai"])

        XCTAssertNil(rows(["mac-b": [item("1")]]).first?.hostBadge)
    }

    func testRowsNeedingYouComeFirstThenTheNewestOffer() {
        let result = rows(["mac-b": [item("old", offset: 0), item("new", offset: 60),
                                     item("elsewhere", canPostHere: false, offset: 120)]])

        XCTAssertEqual(result.compactMap(\.perriDecisionId), ["new", "old", "elsewhere"])
    }

    func testEveryDecisionRowIsInTheNeedsYouGroup() {
        let result = rows(["mac-b": [item("1"), item("2", canPostHere: false)]], jobs: [job("p1")])

        let groups = QueueStateGroups.groups(from: result)

        XCTAssertEqual(groups.first?.kind, .needsYou)
        XCTAssertEqual(Set(groups.first?.rows.compactMap(\.perriDecisionId) ?? []), ["1", "2"])
    }

    func testTheQueueBadgeCountsOnlyTheDecisionsThisPhoneCanPost() {
        let result = rows(["mac-b": [item("1"), item("2", canPostHere: false)], "air": [item("3")]],
                          jobs: [job("p1", state: "awaiting")])

        XCTAssertEqual(TabBadges.queue(waiting: [], rows: result), 2)
    }

    func testTappingADecisionOpensThePerriTab() {
        XCTAssertEqual(TabRoute.perriDecision(host: "mac-b", id: "1").tab, .perri)
    }

    // MARK: - From the card

    private func batchItem(state: String = "open", recommendation: String = "approve") throws
        -> PerriDecisionQueueItem? {
        let card = try PerriAnswerFixture.card(2) {
            $0["state"] = state
            $0["recommendation"] = recommendation
        }
        return PerriDecisionQueueItem(PerriDecisionCardModel(PerriAnswerFixture.input(card)))
    }

    func testABatchIsOneItemAndCountsOnce() throws {
        let item = try XCTUnwrap(try batchItem())

        XCTAssertEqual(item.text, "3 dependency bumps · Perri recommends Approve all")
        XCTAssertTrue(item.canPostHere)
        XCTAssertEqual(item.offeredAt, Date(timeIntervalSince1970: 1_794_999_990))
        XCTAssertEqual(TabBadges.queue(waiting: [], rows: rows(["mac-b": [item]])), 1)
    }

    func testOnlyAnOpenDecisionPerriDidNotSkipIsAnItem() throws {
        for state in ["posting", "posted", "left", "stale", "not_posted", "answered_on_github", "new_state"] {
            XCTAssertNil(try batchItem(state: state), state)
        }
        XCTAssertNil(try batchItem(recommendation: "skip"))
    }
}
