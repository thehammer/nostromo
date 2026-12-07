// NostromoKit — TabBadgesTests.swift
//
// What the phone's Queue tab lists and what its two badges count. The Queue badge is the "Needs you"
// count of the rows the tab lists (sessions are the Sessions tab's); the Perri badge is the PRs
// waiting for the operator's review, each counted once however many Macs list it.

import XCTest
@testable import NostromoKit

final class TabBadgesTests: XCTestCase {

    // MARK: Fixtures

    private func row(_ id: String, kind: MergedQueueRow.Kind, host: String? = nil, state: String? = nil,
                     needsYou: Bool = false) -> MergedQueueRow {
        MergedQueueRow(id: "\(host ?? "")|\(kind)|\(id)", kind: kind, host: host, hostBadge: nil,
                       isMetadataOnly: false, needsYou: needsYou, text: id, recency: nil, job: nil,
                       session: nil, footnote: nil, isLastKnown: false, lastKnownLabel: nil, jobState: state)
    }

    private func job(_ id: String, _ state: String, host: String? = nil) -> MergedQueueRow {
        // A merged awaiting job is always flagged "needs you".
        row(id, kind: .job, host: host, state: state, needsYou: state == "awaiting")
    }

    private func item(_ repo: String, _ number: Int, _ bucket: String) -> PrQueueItem {
        PrQueueItem(repo: repo, number: number, title: "t", author: "a", bucket: bucket, newActivity: false,
                    url: "https://github.com/\(repo)/pull/\(number)", ciState: .unknown, headSha: "sha")
    }

    private func hostedRow(_ host: String, _ repo: String, _ number: Int, _ bucket: String) -> HostedPerriRow {
        HostedPerriRow(id: "\(host)|\(repo)#\(number)#\(bucket)", host: host, bucket: bucket, text: "t",
                       secondary: nil, newActivity: false, ciState: .unknown, isPseudonymous: false, url: nil)
    }

    private func section(_ host: String, _ rows: [HostedPerriRow]) -> PerriHostSection {
        PerriHostSection(host: HostEntry(name: host, egress: .personal, isPrimary: false, connected: true),
                         title: host, lastKnownLabel: nil, rows: rows)
    }

    // MARK: Queue tab rows

    func testTheQueueTabListsNoSessionsOfAnyMac() {
        let rows = [row("s1", kind: .session), row("s2", kind: .session, host: "kobe"),
                    job("j", "running"), row("a", kind: .approval), row("d", kind: .decision, host: "kobe")]
        XCTAssertEqual(TabBadges.queueTabRows(rows).map(\.kind), [.job, .approval, .decision])
    }

    func testTheQueueTabKeepsEveryOtherRowInOrder() {
        let rows = [job("a", "failed"), job("b", "queued"), job("c", "succeeded")]
        XCTAssertEqual(TabBadges.queueTabRows(rows).map(\.text), ["a", "b", "c"])
    }

    // MARK: Queue badge

    func testSessionsNeverCountTowardTheQueueBadge() {
        XCTAssertEqual(TabBadges.queue(rows: [row("s1", kind: .session), row("s2", kind: .session, host: "kobe")]), 0)
    }

    func testRunningQueuedAndDoneJobsDoNotCount() {
        let rows = [job("r", "running"), job("q", "queued"), job("d", "succeeded")]
        XCTAssertEqual(TabBadges.queue(rows: rows), 0)
    }

    func testAnAwaitingJobCountsOne() {
        XCTAssertEqual(TabBadges.queue(rows: [job("w", "awaiting")]), 1)
    }

    func testAnApprovalRowCountsOne() {
        XCTAssertEqual(TabBadges.queue(rows: [row("a", kind: .approval, needsYou: true)]), 1)
    }

    func testASatelliteDecisionCountsOne() {
        XCTAssertEqual(TabBadges.queue(rows: [row("d", kind: .decision, host: "kobe", needsYou: true)]), 1)
    }

    func testTheQueueBadgeCountsOnlyWhatNeedsTheOperatorAmongMixedRows() {
        let rows = [job("w", "awaiting"), job("r", "running"), job("q", "queued"), job("d", "succeeded"),
                    row("a", kind: .approval, needsYou: true), row("d", kind: .decision, host: "kobe", needsYou: true),
                    row("s", kind: .session), row("s2", kind: .session, host: "kobe")]
        XCTAssertEqual(TabBadges.queue(rows: rows), 3)
    }

    func testAnEmptyQueueCountsZero() {
        XCTAssertEqual(TabBadges.queue(rows: []), 0)
    }

    // MARK: Perri badge

    func testRequestedAndNeedsReviewPrsOnThePrimaryBothCount() {
        let queue = [item("acme/web", 1, "requested"), item("acme/web", 2, "needs_review")]
        XCTAssertEqual(TabBadges.perri(primaryQueue: queue, sections: []), 2)
    }

    func testChangesRequestedAndDependabotPrsDoNotCount() {
        let queue = [item("acme/web", 1, "changes_req"), item("acme/web", 2, "dependabot")]
        let sections = [section("kobe", [hostedRow("kobe", "acme/web", 3, "changes_req"),
                                         hostedRow("kobe", "acme/web", 4, "dependabot")])]
        XCTAssertEqual(TabBadges.perri(primaryQueue: queue, sections: sections), 0)
    }

    func testAPrRequestedOnTwoMacsCountsOnce() {
        let sections = [section("kobe", [hostedRow("kobe", "acme/web", 7, "requested")]),
                        section("tokyo", [hostedRow("tokyo", "acme/web", 7, "requested")])]
        XCTAssertEqual(TabBadges.perri(primaryQueue: nil, sections: sections), 1)
    }

    func testAPrOnThePrimaryAndOnASatelliteCountsOnce() {
        let sections = [section("kobe", [hostedRow("kobe", "acme/web", 7, "needs_review")])]
        XCTAssertEqual(TabBadges.perri(primaryQueue: [item("acme/web", 7, "requested")], sections: sections), 1)
    }

    func testDifferentPrsOnDifferentMacsAllCount() {
        let sections = [section("kobe", [hostedRow("kobe", "acme/web", 7, "requested")]),
                        section("tokyo", [hostedRow("tokyo", "acme/api", 7, "requested"),
                                          hostedRow("tokyo", "acme/web", 8, "needs_review")])]
        XCTAssertEqual(TabBadges.perri(primaryQueue: [item("acme/web", 1, "requested")], sections: sections), 4)
    }

    func testANilPrimaryQueueCountsOnlyTheSections() {
        let sections = [section("kobe", [hostedRow("kobe", "acme/web", 7, "requested")])]
        XCTAssertEqual(TabBadges.perri(primaryQueue: nil, sections: sections), 1)
        XCTAssertEqual(TabBadges.perri(primaryQueue: nil, sections: []), 0)
    }
}
