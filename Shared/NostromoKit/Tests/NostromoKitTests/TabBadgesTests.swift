// NostromoKit — TabBadgesTests.swift
//
// What the phone's Queue tab lists and what the tab badges count. The Queue tab lists Mother jobs only;
// each waiting item has one home tab (decisions and approvals: Sessions; Mother and unknown kinds: Queue;
// reviews: Perri), so the three badges sum to the app icon's number. Without a push model the Perri
// badge is the PRs the daemon put in **Needs you** (never a bump that is ready, a PR waiting on its author, held, deferred, ignored or with
// checks not ready), each counted once however many Macs list it, and never a work Mac's.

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

    private func item(_ repo: String, _ number: Int, _ group: QueueGroup?) -> PrQueueItem {
        PrQueueItem(repo: repo, number: number, title: "t", author: "a", bucket: "needs_review", newActivity: false,
                    url: "https://github.com/\(repo)/pull/\(number)", ciState: .unknown, headSha: "sha", group: group)
    }

    private struct Satellite {
        let name: String
        let egress: HostEgress
        let queue: [PrQueueItem]
        var hidden: [PrQueueItem] = []
    }

    private func personal(_ name: String, _ queue: [PrQueueItem], hidden: [PrQueueItem] = []) -> Satellite {
        Satellite(name: name, egress: .personal, queue: queue, hidden: hidden)
    }

    private func work(_ name: String, _ queue: [PrQueueItem], hidden: [PrQueueItem] = []) -> Satellite {
        Satellite(name: name, egress: .work, queue: queue, hidden: hidden)
    }

    /// The sections the Perri tab draws for these satellites, built the way the app builds them.
    private func sections(_ satellites: [Satellite]) -> [PerriHostSection] {
        var hosts = [HostEntry(name: "Sendai", egress: .personal, isPrimary: true, connected: true)]
        var state: [String: HostedPerriState] = [:]
        for satellite in satellites {
            hosts.append(HostEntry(name: satellite.name, egress: satellite.egress, isPrimary: false, connected: true))
            state[satellite.name] = HostedPerriState(queue: satellite.queue, hidden: satellite.hidden)
        }
        return HostedPerri.sections(hostedPerri: state, hosts: hosts, scope: .all, includePrimary: true,
                                    now: Date(timeIntervalSince1970: 1_797_336_000))
    }

    // MARK: Queue tab rows

    func testTheQueueTabListsMotherJobsOnly() {
        let rows = [row("s1", kind: .session), row("s2", kind: .session, host: "kobe"),
                    job("j", "running"), row("a", kind: .approval), row("d", kind: .decision, host: "kobe")]
        XCTAssertEqual(TabBadges.queueTabRows(rows).map(\.kind), [.job])
    }

    func testTheQueueTabKeepsEveryJobInOrderWhateverItsState() {
        let rows = [job("a", "failed"), job("b", "queued"), job("c", "succeeded"), job("d", "awaiting", host: "kobe")]
        XCTAssertEqual(TabBadges.queueTabRows(rows).map(\.text), ["a", "b", "c", "d"])
    }

    // MARK: Tab badges: one home per item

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

    /// An item of a kind this build does not know; `kind` is only a placeholder.
    private func waitingGeneric(_ ref: String, placeholder: PushKindWire = .decision) -> PushWaitingItemWire {
        PushWaitingItemWire(itemRef: ref, kind: placeholder, host: "tokyo", ref: nil, isGeneric: true)
    }

    private func badges(_ waiting: [PushWaitingItemWire]) -> [Int] {
        [TabBadges.sessions(waiting: waiting), TabBadges.queue(waiting: waiting), TabBadges.perri(waiting: waiting)]
    }

    func testNothingWaitingCountsZeroOnEveryTab() {
        XCTAssertEqual(badges([]), [0, 0, 0])
        XCTAssertNil(TabBadges.firstHome(waiting: []))
    }

    func testADecisionOrAnApprovalCountsOnSessionsAlone() {
        for item in [waitingDecision("d", host: "kobe"), waitingDecision("d2", mayAnswer: false), waitingApproval("a")] {
            XCTAssertEqual(badges([item]), [1, 0, 0], item.itemRef)
        }
    }

    func testAMotherJobCountsOnQueueAlone() {
        XCTAssertEqual(badges([waitingJob("j")]), [0, 1, 0])
    }

    func testAReviewCountsOnPerriAlone() {
        XCTAssertEqual(badges([waitingReview("r")]), [0, 0, 1])
    }

    func testAGenericItemCountsOnQueueWhateverItsPlaceholderKind() {
        for placeholder in [PushKindWire.decision, .approval, .review, .mother] {
            XCTAssertEqual(badges([waitingGeneric("g", placeholder: placeholder)]), [0, 1, 0], "\(placeholder)")
        }
    }

    func testEveryItemCountsOnExactlyOneTab() {
        let waiting = [waitingDecision("d1"), waitingDecision("d2", mayAnswer: false), waitingApproval("a"),
                       waitingJob("j"), waitingReview("r"), waitingGeneric("g")]
        XCTAssertEqual(badges(waiting), [3, 2, 1])
        XCTAssertEqual(badges(waiting).reduce(0, +), waiting.count)
    }

    func testTheQueueTabsWaitingListHoldsWhatTheQueueBadgeCounts() {
        let waiting = [waitingDecision("d1"), waitingDecision("d2", host: "kobe", mayAnswer: false),
                       waitingApproval("a"), waitingJob("j"), waitingReview("r"), waitingGeneric("g")]
        let list = WaitingList.make(waiting: waiting, departed: [], home: .queue,
                                    now: Date(timeIntervalSince1970: 1_800_000_000))
        XCTAssertEqual(TabBadges.queue(waiting: waiting), list.count)
        XCTAssertEqual(Set((list.answerHere + list.needsMac).map(\.itemRef)), ["j", "g"])
    }

    func testTheFirstHomeWithSomethingWaitingIsSessionsThenQueueThenPerri() {
        XCTAssertEqual(TabBadges.firstHome(waiting: [waitingReview("r"), waitingJob("j"), waitingApproval("a")]), .sessions)
        XCTAssertEqual(TabBadges.firstHome(waiting: [waitingReview("r"), waitingJob("j")]), .queue)
        XCTAssertEqual(TabBadges.firstHome(waiting: [waitingReview("r")]), .perri)
    }

    func testTheThreeBadgesSumToTheBadgeTheSameFrameCarries() throws {
        let items: [[String: Any]] = [
            ["item_ref": "d1", "kind": "decision", "host": "tokyo", "may_answer": true, "request_id": "r1"],
            ["item_ref": "a1", "kind": "approval", "host": "sendai", "may_answer": true, "tag": "claudia-7f3a9c"],
            ["item_ref": "j1", "kind": "mother", "host": "kobe", "ref": "Job 3f9a1c2e"],
            ["item_ref": "p1", "kind": "review", "host": "kobe", "ref": "PR #4821"],
            ["item_ref": "n1", "kind": "somethingnew", "host": "tokyo"],
        ]
        let frame: [String: Any] = ["type": "push_waiting", "badge": 5, "items": items]
        guard case .pushWaiting(let decoded, let badge) = ServerMsg.decode(from: try JSONSerialization.data(withJSONObject: frame))
        else { return XCTFail("push_waiting did not decode") }
        XCTAssertEqual(badges(decoded).reduce(0, +), badge, "the tab badges and the app icon say the same number")
        XCTAssertEqual(badges(decoded), [2, 2, 1])
    }

    // MARK: Perri badge

    func testEveryPrTheDaemonPutInNeedsYouOnThePrimaryCounts() {
        let queue = [item("acme/web", 1, .needsYou), item("acme/web", 2, .needsYou)]
        XCTAssertEqual(TabBadges.perri(primaryQueue: queue, sections: []), 2)
    }

    func testNoOtherGroupEverCountsOnThePrimaryOrOnASatellite() {
        let others: [QueueGroup] = [.bumpsReady, .awaitingAuthor, .approvedReplies, .held, .deferred, .ignored, .ciNotReady]
        let queue = others.enumerated().map { item("acme/web", $0.offset + 1, $0.element) }
        let satellite = personal("studio", others.enumerated().map { item("acme/api", $0.offset + 1, $0.element) },
                                 hidden: others.enumerated().map { item("acme/cli", $0.offset + 1, $0.element) })

        XCTAssertEqual(TabBadges.perri(primaryQueue: queue, sections: sections([satellite])), 0)
    }

    func testARowWithNoGroupOrAGroupThisBuildDoesNotKnowCountsBecauseItNeedsTheOperator() {
        let queue = [item("acme/web", 1, nil), item("acme/web", 2, .unknown)]
        XCTAssertEqual(TabBadges.perri(primaryQueue: queue, sections: []), 2)
        XCTAssertEqual(TabBadges.perri(primaryQueue: nil, sections: sections([personal("studio", queue)])), 2)
    }

    func testTheOldBucketsNoLongerDecideWhatCounts() {
        // `requested` and `needs_review` used to count; the daemon's group is what counts now.
        let held = PrQueueItem(repo: "acme/web", number: 1, title: "t", author: "a", bucket: "requested",
                               newActivity: false, url: "", ciState: .unknown, headSha: "", group: .held)
        let waiting = PrQueueItem(repo: "acme/web", number: 2, title: "t", author: "a", bucket: "needs_review",
                                  newActivity: false, url: "", ciState: .unknown, headSha: "", group: .awaitingAuthor)
        let dependabot = PrQueueItem(repo: "acme/web", number: 3, title: "t", author: "a", bucket: "dependabot",
                                     newActivity: false, url: "", ciState: .unknown, headSha: "", group: .needsYou)

        XCTAssertEqual(TabBadges.perri(primaryQueue: [held, waiting, dependabot], sections: []), 1)
    }

    func testAPrInNeedsYouOnTwoPersonalMacsCountsOnce() {
        let satellites = [personal("kobe", [item("acme/web", 7, .needsYou)]),
                          personal("tokyo", [item("acme/web", 7, .needsYou)])]
        XCTAssertEqual(TabBadges.perri(primaryQueue: nil, sections: sections(satellites)), 1)
    }

    func testAPrOnThePrimaryAndOnAPersonalSatelliteCountsOnce() {
        let satellite = personal("kobe", [item("acme/web", 7, .needsYou)])
        XCTAssertEqual(TabBadges.perri(primaryQueue: [item("acme/web", 7, .needsYou)],
                                       sections: sections([satellite])), 1)
    }

    func testDifferentPrsOnDifferentMacsAllCount() {
        let satellites = [personal("kobe", [item("acme/web", 7, .needsYou)]),
                          personal("tokyo", [item("acme/api", 7, .needsYou), item("acme/web", 8, .needsYou)])]
        XCTAssertEqual(TabBadges.perri(primaryQueue: [item("acme/web", 1, .needsYou)],
                                       sections: sections(satellites)), 4)
    }

    func testAWorkMacsRowsNeverCountButAPersonalMacsDo() {
        let satellites = [work("kobe", [item("r-a9c56c1a", 3, .needsYou), item("acme/web", 9, .needsYou)]),
                          personal("studio", [item("acme/web", 8, .needsYou)])]
        XCTAssertEqual(TabBadges.perri(primaryQueue: nil, sections: sections(satellites)), 1)
        XCTAssertEqual(TabBadges.perri(primaryQueue: nil, sections: sections([satellites[0]])), 0)
    }

    func testAPrOnAWorkMacAndAPersonalMacCountsOnceFromThePersonalOne() {
        let satellites = [work("kobe", [item("acme/web", 9, .needsYou)]),
                          personal("studio", [item("acme/web", 9, .needsYou)])]
        XCTAssertEqual(TabBadges.perri(primaryQueue: nil, sections: sections(satellites)), 1)
    }

    func testANilPrimaryQueueCountsOnlyTheSections() {
        let satellite = personal("kobe", [item("acme/web", 7, .needsYou)])
        XCTAssertEqual(TabBadges.perri(primaryQueue: nil, sections: sections([satellite])), 1)
        XCTAssertEqual(TabBadges.perri(primaryQueue: nil, sections: []), 0)
    }

    // MARK: Spoken labels

    func testThePerriTabSaysHowManyPullRequestsNeedYourReview() {
        XCTAssertEqual(TabBadges.perriLabel(count: 2), "Reviews: 2 pull requests need your review")
        XCTAssertEqual(TabBadges.perriLabel(count: 1), "Reviews: 1 pull request needs your review")
        XCTAssertEqual(TabBadges.perriLabel(count: 0), "Reviews: no pull requests need your review")
        XCTAssertEqual(TabBadges.perriLabel(count: 14), "Reviews: 14 pull requests need your review")
    }

    func testTheQueueTabSaysHowManyAreWaitingOnYou() {
        XCTAssertEqual(TabBadges.queueLabel(count: 3), "Jobs: 3 waiting on you")
        XCTAssertEqual(TabBadges.queueLabel(count: 0), "Jobs: 0 waiting on you")
    }
}

// MARK: - Perri's decisions

extension TabBadgesTests {

    func testTheQueueTabListsMotherJobsAndPerrisDecisions() {
        let rows = [row("s", kind: .session), row("p", kind: .perriDecision, host: "kobe", needsYou: true),
                    job("j", "running"), row("a", kind: .approval), row("d", kind: .decision, host: "kobe"),
                    row("q", kind: .perriDecision, host: "kobe")]

        XCTAssertEqual(TabBadges.queueTabRows(rows).map(\.text), ["p", "j", "q"])
    }

    func testTheQueueBadgeAddsTheDecisionsThisPhoneCanPostToTheWaitingItems() {
        let waiting = [waitingJob("j"), waitingReview("r")]
        let rows = [row("p", kind: .perriDecision, host: "kobe", needsYou: true),
                    row("q", kind: .perriDecision, host: "kobe"), job("a", "awaiting"),
                    row("s", kind: .approval, needsYou: true)]

        XCTAssertEqual(TabBadges.queue(waiting: waiting, rows: rows), 2, "the job and one decision")
        XCTAssertEqual(TabBadges.queue(waiting: waiting, rows: []), TabBadges.queue(waiting: waiting))
        XCTAssertEqual(TabBadges.queue(waiting: [], rows: rows), 1)
    }

    func testPerrisDecisionsDoNotMoveThePerriBadge() {
        XCTAssertEqual(TabBadges.perri(waiting: [waitingReview("r")]), 1)
        XCTAssertEqual(TabBadges.perri(waiting: []), 0)
    }
}
