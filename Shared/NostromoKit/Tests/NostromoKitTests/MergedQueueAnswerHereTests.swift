// NostromoKit — MergedQueueAnswerHereTests.swift
//
// The footnote of an approval row in the merged queue: "Answer it here" only where this phone may
// answer the prompt itself (a personal host whose focus is in `answerHereFocuses`, keyed
// `host|tag`); "Answer it on your Mac" everywhere else (a work host, an absent key, the primary).

import XCTest
@testable import NostromoKit

final class MergedQueueAnswerHereTests: XCTestCase {

    private func approvalRows(host: String = "kobe", egress: [String: HostEgress],
                              answerHere: Set<String>) -> [MergedQueueRow] {
        MergedQueue.rows(primaryJobs: [], primarySessions: [], hostedJobs: [:], hostedSessions: [:],
                         egress: egress, primaryName: "Sendai", approvalCounts: [host: ["cody-1": 1]],
                         answerHereFocuses: answerHere)
    }

    func testAPersonalHostsApprovalRowOfAnAnswerableFocusSaysAnswerItHere() throws {
        let row = try XCTUnwrap(approvalRows(egress: ["kobe": .personal], answerHere: ["kobe|cody-1"]).first)

        XCTAssertEqual(row.kind, .approval)
        XCTAssertEqual(row.footnote, "Answer it here")
    }

    func testAWorkHostsApprovalRowNeverSaysAnswerItHere() throws {
        let row = try XCTUnwrap(approvalRows(egress: ["kobe": .work], answerHere: ["kobe|cody-1"]).first)

        XCTAssertEqual(row.footnote, "Answer it on your Mac")
    }

    func testAnApprovalRowWhoseFocusIsNotAnswerableSaysAnswerItOnYourMac() throws {
        let absent = try XCTUnwrap(approvalRows(egress: ["kobe": .personal], answerHere: []).first)
        let otherFocus = try XCTUnwrap(approvalRows(egress: ["kobe": .personal], answerHere: ["kobe|cody-2"]).first)
        let otherHost = try XCTUnwrap(approvalRows(egress: ["kobe": .personal], answerHere: ["studio|cody-1"]).first)

        XCTAssertEqual(absent.footnote, "Answer it on your Mac")
        XCTAssertEqual(otherFocus.footnote, "Answer it on your Mac")
        XCTAssertEqual(otherHost.footnote, "Answer it on your Mac")
    }

    func testAnUnknownHostIsTreatedAsWorkAndNeverSaysAnswerItHere() throws {
        let row = try XCTUnwrap(approvalRows(egress: [:], answerHere: ["kobe|cody-1"]).first)

        XCTAssertEqual(row.footnote, "Answer it on your Mac")
    }

    func testThePrimarysOwnApprovalRowNeverSaysAnswerItHere() throws {
        let row = try XCTUnwrap(MergedQueue.rows(
            primaryJobs: [], primarySessions: [], hostedJobs: [:], hostedSessions: [:], egress: [:],
            primaryName: "Sendai", approvalCounts: ["": ["cody-1": 1]], answerHereFocuses: ["|cody-1"]).first)

        XCTAssertEqual(row.footnote, "Answer it on your Mac")
    }
}
