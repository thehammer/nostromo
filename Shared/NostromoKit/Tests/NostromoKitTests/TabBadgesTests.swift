// NostromoKit — TabBadgesTests.swift
//
// What the phone's Queue tab lists and what its two badges count. The Queue tab lists every row but a
// session's (those are the Sessions tab's); its badge is the "Waiting on you" count, the number the
// primary computed for the app icon from `push_waiting`; the Perri badge is the PRs waiting for the
// operator's review, each counted once however many Macs list it.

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

    private func waitingDecision(_ ref: String, host: String = "tokyo", mayAnswer: Bool = true) -> PushWaitingItemWire {
        PushWaitingItemWire(itemRef: ref, kind: .decision, host: host, ref: nil, mayAnswer: mayAnswer,
                            requestId: "req-\(ref)")
    }

    private func waitingApproval(_ ref: String) -> PushWaitingItemWire {
        PushWaitingItemWire(itemRef: ref, kind: .approval, host: "sendai", ref: nil, mayAnswer: true,
                            tag: "claudia-7f3a9c")
    }

    private func waitingJob(_ ref: String) -> PushWaitingItemWire {
        PushWaitingItemWire(itemRef: ref, kind: .mother, host: "kobe", ref: "Job 3f9a1c2e")
    }

    private func waitingReview(_ ref: String) -> PushWaitingItemWire {
        PushWaitingItemWire(itemRef: ref, kind: .review, host: "kobe", ref: "PR #4821")
    }

    func testNothingWaitingCountsZero() {
        XCTAssertEqual(TabBadges.queue(waiting: []), 0)
    }

    func testEveryItemThePrimaryListsAsWaitingCountsOne() {
        XCTAssertEqual(TabBadges.queue(waiting: [waitingJob("j")]), 1)
        XCTAssertEqual(TabBadges.queue(waiting: [waitingApproval("a")]), 1)
        XCTAssertEqual(TabBadges.queue(waiting: [waitingDecision("d", host: "kobe")]), 1)
        XCTAssertEqual(TabBadges.queue(waiting: [waitingReview("r")]), 1)
    }

    func testTheBadgeCountsItemsThisPhoneCanAnswerAndItemsThatNeedAMacAlike() {
        let waiting = [waitingDecision("d1"), waitingDecision("d2", mayAnswer: false), waitingApproval("a"),
                       waitingJob("j"), waitingReview("r")]
        XCTAssertEqual(TabBadges.queue(waiting: waiting), 5)
    }

    func testTheQueueBadgeIsTheWaitingOnYouListsCount() {
        let waiting = [waitingDecision("d1"), waitingDecision("d2", host: "kobe", mayAnswer: false),
                       waitingApproval("a"), waitingJob("j")]
        let list = WaitingList.make(waiting: waiting, departed: [], now: Date(timeIntervalSince1970: 1_800_000_000))
        XCTAssertEqual(TabBadges.queue(waiting: waiting), list.count)
    }

    func testTheQueueBadgeIsTheBadgeTheSameFrameCarries() throws {
        let items: [[String: Any]] = [
            ["item_ref": "d1", "kind": "decision", "host": "tokyo", "may_answer": true, "request_id": "r1"],
            ["item_ref": "a1", "kind": "approval", "host": "sendai", "may_answer": true, "tag": "claudia-7f3a9c"],
            ["item_ref": "j1", "kind": "mother", "host": "kobe", "ref": "Job 3f9a1c2e"],
        ]
        let frame: [String: Any] = ["type": "push_waiting", "badge": 3, "items": items]
        guard case .pushWaiting(let decoded, let badge) = ServerMsg.decode(from: try JSONSerialization.data(withJSONObject: frame))
        else { return XCTFail("push_waiting did not decode") }
        XCTAssertEqual(TabBadges.queue(waiting: decoded), badge, "the tab badge and the app icon say the same number")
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
