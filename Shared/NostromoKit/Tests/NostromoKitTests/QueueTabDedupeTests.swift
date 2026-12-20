// NostromoKit — QueueTabDedupeTests.swift
//
// The phone's Queue tab showed one decision twice: once as the "Waiting on you" list's "answer here" row
// (from `push_waiting`) and once as a "Needs you" row of the merged queue (from the satellite's held
// decision). The tab's badge counted it once. The merged queue's rows now give way to the item the
// Waiting list already shows, so each waiting item is on screen once and the rows agree with the badge.

import XCTest
@testable import NostromoKit

final class QueueTabDedupeTests: XCTestCase {

    // MARK: Helpers

    /// Host and device names come wrapped in bidi isolates; compare the visible text.
    private static func plain(_ text: String) -> String {
        String(text.unicodeScalars.filter { $0.properties.generalCategory != .format })
    }

    private let now = Date(timeIntervalSince1970: 1_800_000_000)

    private func job(_ id: String) -> MotherJob { MotherJob(id: id, state: "running", title: "A title") }

    private func session(_ tag: String) -> SessionInfo {
        SessionInfo(tag: tag, agentName: "cody", viewName: "view", sessionId: nil, alive: true,
                    remoteControl: false, state: .idle, stopReason: nil, mcpBridgeConnected: nil)
    }

    private func decision(_ requestId: String = "R1", host: String = "kobe") -> HostedDecision {
        HostedDecision(host: host, tag: "claudia", requestId: requestId, prompt: "Deploy?", youMayAnswer: true)
    }

    private func decisionItem(_ requestId: String = "R1", host: String = "kobe") -> PushWaitingItemWire {
        PushWaitingItemWire(itemRef: "decision:\(requestId)", kind: .decision, host: host, ref: nil,
                            mayAnswer: true, requestId: requestId)
    }

    private func approvalItem(host: String, tag: String) -> PushWaitingItemWire {
        PushWaitingItemWire(itemRef: "approval:\(host):\(tag)", kind: .approval, host: host, ref: nil,
                            mayAnswer: true, tag: tag)
    }

    private func rows(primaryJobs: [MotherJob] = [], primarySessions: [SessionInfo] = [],
                      hostedJobs: [String: [MotherJob]] = [:],
                      hostedDecisions: [String: [HostedDecision]] = [:],
                      approvalCounts: [String: [String: Int]] = [:],
                      focusLabels: [String: [String: String]] = [:],
                      egress: [String: HostEgress] = ["kobe": .personal]) -> [MergedQueueRow] {
        MergedQueue.rows(primaryJobs: primaryJobs, primarySessions: primarySessions, hostedJobs: hostedJobs,
                         hostedSessions: [:], egress: egress, primaryName: "Sendai",
                         hostedDecisions: hostedDecisions, approvalCounts: approvalCounts,
                         focusLabels: focusLabels)
    }

    private var heldDecision: [String: [HostedDecision]] { ["kobe": [decision()]] }

    // MARK: - (a) The fixture: one decision, shown once

    func testADecisionThePrimaryListsAsWaitingIsOnTheQueueTabOnceAndCountedOnce() {
        let all = rows(hostedDecisions: heldDecision)
        XCTAssertEqual(all.filter { $0.kind == .decision }.count, 1, "the fixture does build the merged row")

        let waiting = [decisionItem()]
        let shown = TabBadges.queueTabRows(all, shown: waiting, primaryHostName: "Sendai")

        XCTAssertTrue(shown.filter { $0.kind == .decision }.isEmpty)
        XCTAssertNil(QueueStateGroups.groups(from: shown).first { $0.kind == .needsYou },
                     "no second copy under Needs you")

        let list = WaitingList.make(waiting: waiting, departed: [], now: now)
        XCTAssertEqual(list.answerHere.count, 1)
        XCTAssertEqual(list.count, 1)
        XCTAssertEqual(list.count, TabBadges.queue(waiting: waiting), "the rows agree with the badge")
    }

    // MARK: - (b) No Waiting list information: today's behaviour

    func testWithoutAWaitingListTheDecisionRowStays() {
        let all = rows(hostedDecisions: heldDecision)
        XCTAssertEqual(TabBadges.queueTabRows(all).filter { $0.kind == .decision }.count, 1)
        XCTAssertEqual(TabBadges.queueTabRows(all, shown: nil, primaryHostName: "Sendai")
                        .filter { $0.kind == .decision }.count, 1)
    }

    // MARK: - (c) After the answer

    func testAnsweringHidesTheRowEvenWhileTheHostStillHoldsTheDecision() {
        let all = rows(hostedDecisions: heldDecision)
        let item = decisionItem()
        let ended = PushEndedWire(how: .answered, byDevice: "iPhone", at: now.addingTimeInterval(-5))
        let departed = [PushDepartedItem(item: item, at: now.addingTimeInterval(-5), ended: ended)]

        // The item left `push_waiting` and sits in "Just answered"; the satellite has not yet dropped it.
        let shown = TabBadges.queueTabRows(all, shown: departed.map(\.item), primaryHostName: "Sendai")
        XCTAssertTrue(shown.filter { $0.kind == .decision }.isEmpty)

        // Once both lists have let go there is nothing on the tab, nothing in the badge, one ended entry.
        let gone = rows()
        XCTAssertTrue(TabBadges.queueTabRows(gone, shown: departed.map(\.item), primaryHostName: "Sendai").isEmpty)
        XCTAssertEqual(TabBadges.queue(waiting: []), 0)

        let list = WaitingList.make(waiting: [], departed: departed, now: now)
        XCTAssertEqual(list.count, 0)
        XCTAssertEqual(list.ended.count, 1)
        XCTAssertEqual(list.ended.first.map { Self.plain($0.how) }, "Answered from iPhone")
    }

    // MARK: - (d) A decision the Waiting list does not hold

    func testASatelliteDecisionNotInPushWaitingStillShowsWithAnswerOnItsHost() {
        let all = rows(hostedDecisions: heldDecision)
        let shown = TabBadges.queueTabRows(all, shown: [], primaryHostName: "Sendai")
        let row = shown.first { $0.kind == .decision }
        XCTAssertNotNil(row)
        XCTAssertEqual(row?.footnote.map(Self.plain), "Answer it on kobe")
    }

    func testADifferentDecisionInTheWaitingListDoesNotHideThisOne() {
        let all = rows(hostedDecisions: heldDecision)
        let shown = TabBadges.queueTabRows(all, shown: [decisionItem("R2")], primaryHostName: "Sendai")
        XCTAssertEqual(shown.filter { $0.kind == .decision }.count, 1)
    }

    // MARK: - (e) Approvals of the primary

    private var primaryApproval: [MergedQueueRow] {
        rows(approvalCounts: ["": ["t1": 1]], focusLabels: ["": ["t1": "Cody"]])
    }

    func testAPrimaryApprovalRowGivesWayToTheSameApprovalInTheWaitingList() {
        let all = primaryApproval
        XCTAssertEqual(all.filter { $0.kind == .approval }.count, 1)
        XCTAssertEqual(all.first?.tag, "t1")
        let shown = TabBadges.queueTabRows(all, shown: [approvalItem(host: "kobe", tag: "t1")],
                                           primaryHostName: "kobe")
        XCTAssertTrue(shown.isEmpty)
    }

    func testAnApprovalRowStaysWhenTheWaitingApprovalHasAnotherTag() {
        let shown = TabBadges.queueTabRows(primaryApproval, shown: [approvalItem(host: "kobe", tag: "t2")],
                                           primaryHostName: "kobe")
        XCTAssertEqual(shown.count, 1)
    }

    func testAPrimaryApprovalRowStaysWhenThePrimarysNameIsUnknown() {
        let shown = TabBadges.queueTabRows(primaryApproval, shown: [approvalItem(host: "kobe", tag: "t1")],
                                           primaryHostName: nil)
        XCTAssertEqual(shown.count, 1, "without a name the row cannot be matched to the item's host")
    }

    func testAPrimaryApprovalRowStaysWhenTheWaitingApprovalIsAnotherMacs() {
        let shown = TabBadges.queueTabRows(primaryApproval, shown: [approvalItem(host: "tokyo", tag: "t1")],
                                           primaryHostName: "kobe")
        XCTAssertEqual(shown.count, 1)
    }

    func testASatelliteApprovalRowGivesWayToTheSameApprovalOnItsOwnHost() {
        let all = rows(approvalCounts: ["kobe": ["t1": 1]], focusLabels: ["kobe": ["t1": "Cody"]])
        XCTAssertEqual(all.first?.host, "kobe")
        let shown = TabBadges.queueTabRows(all, shown: [approvalItem(host: "kobe", tag: "t1")],
                                           primaryHostName: nil)
        XCTAssertTrue(shown.isEmpty)
    }

    // MARK: - (f) A work host's approval

    func testAWorkHostsMetadataOnlyApprovalRowIsNeverHidden() {
        let all = rows(approvalCounts: ["wk": ["t1": 1]], egress: ["wk": .work])
        let row = all.first { $0.kind == .approval }
        XCTAssertEqual(row?.isMetadataOnly, true)
        XCTAssertNil(row?.tag)
        let shown = TabBadges.queueTabRows(all, shown: [approvalItem(host: "wk", tag: "t1")],
                                           primaryHostName: "Sendai")
        XCTAssertEqual(shown.count, 1)
    }

    // MARK: - (g) Sessions and jobs

    func testSessionsAreLeftToTheSessionsTabAndJobsAreNeverHidden() {
        let all = rows(primaryJobs: [job("p1")], primarySessions: [session("cody-1")],
                       hostedJobs: ["kobe": [job("k1")]], hostedDecisions: heldDecision)
        let shown = TabBadges.queueTabRows(all, shown: [decisionItem()], primaryHostName: "Sendai")
        XCTAssertFalse(shown.contains { $0.kind == .session })
        XCTAssertEqual(shown.filter { $0.kind == .job }.count, 2)
        XCTAssertFalse(shown.contains { $0.kind == .decision })

        let withNil = TabBadges.queueTabRows(all)
        XCTAssertFalse(withNil.contains { $0.kind == .session })
        XCTAssertEqual(withNil.filter { $0.kind == .job }.count, 2)
    }
}
