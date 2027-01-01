// NostromoKit — OneHomePerItemTests.swift
//
// Every waiting item has exactly one home tab, and that tab alone lists and counts it:
//   - a session's decision or approval: its row on the Sessions tab (never the Queue tab);
//   - a review: the Perri tab (never the Queue tab or a session row);
//   - a Mother job, or an item of a kind this build does not know: the Queue tab.
// So Sessions + Queue + Perri == the primary's `push_waiting` count == the app icon's badge, and an
// item the primary lists once is never drawn twice because the store also holds it (a decision a Mac
// holds shows in `hostedDecisions` and in `push_waiting`).

import XCTest
import Combine
@testable import NostromoKit

@MainActor
private final class QuietTransport: DaemonTransport {
    let connectedSubject = CurrentValueSubject<Bool, Never>(false)
    let frames = PassthroughSubject<HostedServerMsg, Never>()
    var primaryHostName: String?
    var connected: Bool { connectedSubject.value }
    var connectedPublisher: AnyPublisher<Bool, Never> { connectedSubject.eraseToAnyPublisher() }
    var framePublisher: AnyPublisher<HostedServerMsg, Never> { frames.eraseToAnyPublisher() }
    var connectionStatePublisher: AnyPublisher<ConnectionState, Never> {
        Just(ConnectionState.connecting).eraseToAnyPublisher()
    }
    func start() {}
    func stop() {}
    func send(_ msg: some Encodable) {}
}

@MainActor
private func letMainLoopTurn() async {
    for _ in 0..<3 {
        await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
            RunLoop.main.perform { continuation.resume() }
        }
    }
}

private let now = Date(timeIntervalSince1970: 1_800_000_000)

private func decision(_ ref: String, host: String = "kobe", tag: String? = "t1", requestId: String? = nil,
                      mayAnswer: Bool = true) -> PushWaitingItemWire {
    PushWaitingItemWire(itemRef: ref, kind: .decision, host: host, ref: nil, mayAnswer: mayAnswer,
                        requestId: requestId ?? "req-\(ref)", tag: tag)
}

private func approval(_ ref: String, host: String = "kobe", tag: String = "t1") -> PushWaitingItemWire {
    PushWaitingItemWire(itemRef: ref, kind: .approval, host: host, ref: nil, mayAnswer: true, tag: tag)
}

private func motherJob(_ ref: String = "job-1") -> PushWaitingItemWire {
    PushWaitingItemWire(itemRef: ref, kind: .mother, host: "kobe", ref: "Job 3f9a1c2e")
}

private func review(_ ref: String = "pr-7") -> PushWaitingItemWire {
    PushWaitingItemWire(itemRef: ref, kind: .review, host: "kobe", ref: "acme/web #7")
}

private func generic(_ ref: String = "g-1", placeholder: PushKindWire = .decision) -> PushWaitingItemWire {
    PushWaitingItemWire(itemRef: ref, kind: placeholder, host: "tokyo", ref: nil, tag: "t1", isGeneric: true)
}

private func queueList(_ waiting: [PushWaitingItemWire], departed: [PushDepartedItem] = []) -> WaitingList {
    WaitingList.make(waiting: waiting, departed: departed, home: .queue, now: now)
}

private func sessions(_ waiting: [PushWaitingItemWire], departed: [PushDepartedItem] = [],
                      primaryName: String? = "kobe",
                      rows: Set<SessionNeedsYou.Key> = [.init(host: "", tag: "t1")]) -> SessionNeedsYou {
    SessionNeedsYou.make(waiting: waiting, departed: departed, primaryName: primaryName, rows: rows, now: now)
}

private func badges(_ waiting: [PushWaitingItemWire]) -> [Int] {
    [TabBadges.sessions(waiting: waiting), TabBadges.queue(waiting: waiting), TabBadges.perri(waiting: waiting)]
}

/// The live needs the Sessions tab draws (a decision is one, an approval is its count), `other` included.
private func liveSessionNeeds(_ needs: SessionNeedsYou) -> Int {
    let onRows = needs.byRow.values.joined().reduce(0) { total, need in
        switch need.kind {
        case .decision: return total + 1
        case .approval(let count): return total + count
        case .ended: return total
        }
    }
    return onRows + needs.other.count
}

@MainActor
final class OneHomePerItemTests: XCTestCase {

    private func makeStore() async -> (DaemonStore, QuietTransport) {
        let transport = QuietTransport()
        let store = DaemonStore(client: transport, cache: nil, now: Date.init)
        await letMainLoopTurn()
        return (store, transport)
    }

    private func deliver(_ json: String, via transport: QuietTransport) async {
        transport.frames.send(ServerMsg.decodeHosted(from: Data(json.utf8)))
        await letMainLoopTurn()
    }

    // MARK: (a) A decision the store holds and push_waiting lists shows once, on its session

    func testADecisionBothHeldByTheStoreAndWaitingInPushWaitingIsOnItsSessionRowAndNotOnTheQueueTab() async {
        let (store, transport) = await makeStore()
        await deliver(#"{"type":"decision_request","host":"kobe","tag":"t1","request_id":"R1","prompt":"Deploy?","choices":[],"you_may_answer":true}"#,
                      via: transport)
        XCTAssertEqual(store.hostedDecisions["kobe"]?.map(\.requestId), ["R1"], "the store does hold it")
        let item = decision("i1", host: "kobe", tag: "t1", requestId: "R1")

        XCTAssertTrue(TabBadges.queueTabRows(store.mergedQueue(primaryName: "kobe")).isEmpty)
        XCTAssertEqual(queueList([item]).count, 0)
        XCTAssertTrue(queueList([item]).isEmpty)

        let needs = sessions([item]).needs(host: "", tag: "t1")
        XCTAssertEqual(needs.count, 1)
        XCTAssertEqual(needs.first?.kind, .decision(requestId: "R1"))
        XCTAssertTrue(needs.first?.canAnswerHere == true)
        XCTAssertTrue(sessions([item]).other.isEmpty)
        XCTAssertTrue(sessions([item]).needs(host: "kobe", tag: "t1").isEmpty, "the primary's name is the \"\" row")

        XCTAssertEqual(badges([item]), [1, 0, 0])
    }

    // MARK: (b) A review belongs to Perri alone

    func testAReviewIsNotOnTheQueueTabOrOnAnySessionRowAndCountsOnPerri() {
        let item = review()
        XCTAssertEqual(queueList([item]).count, 0)
        XCTAssertTrue(queueList([item]).isEmpty)
        let needs = sessions([item])
        XCTAssertTrue(needs.byRow.isEmpty)
        XCTAssertTrue(needs.other.isEmpty)
        XCTAssertEqual(TabBadges.perri(waiting: [item]), 1)
        XCTAssertEqual(badges([item]), [0, 0, 1])
    }

    func testAReviewIsListedWithThePerriHomeAndPointsToThePerriTab() {
        let list = WaitingList.make(waiting: [review()], departed: [], home: .perri, now: now)
        XCTAssertEqual(list.count, 1)
        XCTAssertEqual(list.needsMac.first?.footnote, "Review it in the Reviews tab")
    }

    // MARK: (c) After the answer, nothing is waiting anywhere and the session says how it ended

    func testAfterAnAnswerEveryBadgeIsZeroAndTheSessionRowSaysItWasAnsweredFromThePhone() {
        let gone = decision("i1", host: "kobe", tag: "t1", requestId: "R1")
        let departed = [PushDepartedItem(
            item: gone, at: now.addingTimeInterval(-20),
            ended: PushEndedWire(how: .answered, byDevice: "iPhone", byHost: "kobe", at: now.addingTimeInterval(-20)))]

        XCTAssertEqual(badges([]), [0, 0, 0])
        let needs = sessions([], departed: departed).needs(host: "", tag: "t1")
        XCTAssertEqual(needs.count, 1)
        XCTAssertTrue(needs.first?.isEnded == true)
        XCTAssertTrue(needs.first?.line.contains("Answered from") == true)
        XCTAssertTrue(needs.first?.line.contains("iPhone") == true)
        XCTAssertFalse(needs.first?.canAnswerHere == true)
        XCTAssertTrue(queueList([], departed: departed).ended.isEmpty, "the Queue tab does not report a session's answer")
    }

    // MARK: (d) A satellite's decision is not answerable here

    func testASatellitesDecisionSaysWhereToAnswerItAndOffersNoAnswerControl() {
        let item = decision("i1", host: "tokyo", tag: "t1", requestId: "R2", mayAnswer: false)
        let rows: Set<SessionNeedsYou.Key> = [.init(host: "tokyo", tag: "t1")]
        let needs = sessions([item], rows: rows).needs(host: "tokyo", tag: "t1")
        XCTAssertEqual(needs.count, 1)
        XCTAssertFalse(needs.first?.canAnswerHere == true)
        XCTAssertEqual(needs.first?.footnote, ReasonPhrases.answerOn(host: "tokyo"))
        XCTAssertTrue(needs.first?.footnote?.hasPrefix("Answer it on") == true)
        XCTAssertTrue(needs.first?.footnote?.contains("tokyo") == true)
        XCTAssertEqual(queueList([item]).count, 0)
    }

    // MARK: (e) The primary's approval is on its row with its count

    func testAPrimaryApprovalIsOnItsSessionRowWithItsCountAndNotOnTheQueueTab() {
        let waiting = [approval("a1"), approval("a2")]
        let needs = sessions(waiting)
        XCTAssertEqual(needs.approvalCount(host: "", tag: "t1"), 2)
        XCTAssertTrue(needs.other.isEmpty)
        XCTAssertEqual(queueList(waiting).count, 0)
        XCTAssertEqual(badges(waiting), [2, 0, 0])
    }

    // MARK: (f) and (g) What stays on the Queue tab

    func testAMotherJobStaysOnTheQueueTabAndOnNoSessionRow() {
        let item = motherJob()
        XCTAssertEqual(queueList([item]).count, 1)
        XCTAssertTrue(sessions([item]).isEmpty)
        XCTAssertEqual(badges([item]), [0, 1, 0])
    }

    func testAnItemOfAnUnknownKindCountsOnTheQueueTabEvenWhenItNamesASessionTag() {
        for placeholder in [PushKindWire.decision, .approval, .review] {
            let item = generic(placeholder: placeholder)
            XCTAssertEqual(queueList([item]).count, 1, "\(placeholder)")
            XCTAssertTrue(sessions([item], rows: [.init(host: "tokyo", tag: "t1")]).isEmpty, "\(placeholder)")
            XCTAssertEqual(badges([item]), [0, 1, 0], "\(placeholder)")
        }
    }

    // MARK: (h) Nothing is lost when no row matches

    func testADecisionWithNoTagLandsInOther() {
        let item = decision("i1", host: "kobe", tag: nil, requestId: "R1")
        let needs = sessions([item])
        XCTAssertTrue(needs.byRow.isEmpty)
        XCTAssertEqual(needs.other.count, 1)
        XCTAssertEqual(badges([item]), [1, 0, 0])
    }

    func testADecisionFromAHostWithNoSectionLandsInOther() {
        let item = decision("i1", host: "osaka", tag: "t1", requestId: "R1", mayAnswer: false)
        let needs = sessions([item])
        XCTAssertTrue(needs.byRow.isEmpty)
        XCTAssertEqual(needs.other.map(\.itemRef), ["i1"])
    }

    // MARK: (i) The three badges always add up to push_waiting

    func testSessionsQueueAndPerriAddUpToWhatWaitsForMixedFixtures() {
        let fixtures: [[PushWaitingItemWire]] = [
            [],
            [decision("d1")],
            [decision("d1"), decision("d2", host: "tokyo", tag: "t2", mayAnswer: false), approval("a1"), approval("a2")],
            [motherJob(), review(), generic()],
            [decision("d1"), decision("d2", host: "tokyo", tag: "t2", mayAnswer: false), decision("d3", tag: nil),
             approval("a1"), approval("a2", host: "osaka", tag: "t9"), motherJob(), review("pr-1"), review("pr-2"),
             generic("g1"), generic("g2", placeholder: .review)],
        ]
        let rows: Set<SessionNeedsYou.Key> = [.init(host: "", tag: "t1"), .init(host: "tokyo", tag: "t2")]
        for waiting in fixtures {
            let b = badges(waiting)
            XCTAssertEqual(b.reduce(0, +), waiting.count)
            XCTAssertEqual(b[0], liveSessionNeeds(sessions(waiting, rows: rows)), "the Sessions rows agree with the badge")
            XCTAssertEqual(b[1], queueList(waiting).count, "the Queue list agrees with the badge")
            XCTAssertEqual(b[2], WaitingList.make(waiting: waiting, departed: [], home: .perri, now: now).count)
        }
    }

    func testTheThreeBadgesEqualTheBadgeOfADecodedPushWaitingFrame() throws {
        let items: [[String: Any]] = [
            ["item_ref": "d1", "kind": "decision", "host": "kobe", "may_answer": true, "request_id": "R1", "tag": "t1"],
            ["item_ref": "a1", "kind": "approval", "host": "kobe", "may_answer": true, "tag": "t1"],
            ["item_ref": "j1", "kind": "mother", "host": "kobe", "ref": "Job 3f9a1c2e"],
            ["item_ref": "p1", "kind": "review", "host": "kobe", "ref": "acme/web #7"],
            ["item_ref": "n1", "kind": "somethingnew", "host": "tokyo", "tag": "t1"],
        ]
        let frame: [String: Any] = ["type": "push_waiting", "badge": 5, "items": items]
        guard case .pushWaiting(let decoded, let badge) = ServerMsg.decode(from: try JSONSerialization.data(withJSONObject: frame))
        else { return XCTFail("push_waiting did not decode") }
        XCTAssertEqual(badges(decoded).reduce(0, +), badge)
        XCTAssertEqual(badges(decoded), [2, 2, 1])
        XCTAssertEqual(liveSessionNeeds(sessions(decoded)), 2)
    }

    // MARK: (j) Without a push model the store's own lists stand in

    func testWithoutAPushModelASatellitesHeldDecisionShowsOnItsRow() async {
        let (store, transport) = await makeStore()
        await deliver(#"{"type":"decision_request","host":"tokyo","tag":"t2","request_id":"R2","prompt":"Ship it?","choices":[],"you_may_answer":false}"#,
                      via: transport)

        let rows: Set<SessionNeedsYou.Key> = [.init(host: "tokyo", tag: "t2")]
        let needs = store.sessionNeedsYou(waiting: nil, departed: [], rows: rows, primaryAddress: nil, now: now)
        let onRow = needs.needs(host: "tokyo", tag: "t2")
        XCTAssertEqual(onRow.count, 1)
        XCTAssertEqual(onRow.first?.kind, .decision(requestId: "R2"))
        XCTAssertFalse(onRow.first?.canAnswerHere == true)
        XCTAssertEqual(onRow.first?.footnote, ReasonPhrases.answerOn(host: "tokyo"))
        XCTAssertTrue(needs.other.isEmpty)

        let noRow = store.sessionNeedsYou(waiting: nil, departed: [], rows: [], primaryAddress: nil, now: now)
        XCTAssertEqual(noRow.other.count, 1, "with no row to draw it on, it is kept for Other Macs")
    }

    // MARK: (k) A fallback approval is never answerable; the paired Mac's name set

    func testAFallbackApprovalWithNoRowIsKeptWithAnAnswerFootnoteSoNoAnswerButtonShows() async {
        let (store, transport) = await makeStore()
        await deliver(#"{"type":"approval_pending","host":"tokyo","tag":"t2","count":2}"#, via: transport)
        let needs = store.sessionNeedsYou(waiting: nil, departed: [], rows: [], primaryAddress: nil, now: now)
        XCTAssertEqual(needs.other.count, 1)
        let row = needs.other[0]
        XCTAssertEqual(row.kind, .approval)
        XCTAssertEqual(row.footnote, ReasonPhrases.answerOn(host: "tokyo"),
                       "the Answer button keys on `footnote == nil`, so there must be a footnote")
    }

    func testAnAnswerableFallbackDecisionWithNoRowKeepsNoFootnote() async {
        let (store, transport) = await makeStore()
        await deliver(#"{"type":"decision_request","host":"tokyo","tag":"t2","request_id":"R2","prompt":"Ship it?","choices":[],"you_may_answer":true}"#,
                      via: transport)
        let needs = store.sessionNeedsYou(waiting: nil, departed: [], rows: [], primaryAddress: nil, now: now)
        XCTAssertEqual(needs.other.count, 1)
        XCTAssertNil(needs.other[0].footnote)
        XCTAssertEqual(needs.other[0].target, .decision(host: "tokyo", requestId: "R2"))
    }

    func testADecisionFrameNamingThePairedMacIsHeldAsThePrimarysOwnAndOpensTheDecisionSheet() async {
        let (store, transport) = await makeStore()
        transport.primaryHostName = "kobe"
        await deliver(#"{"type":"decision_request","host":"kobe","tag":"t1","request_id":"R1","prompt":"Deploy?","choices":[],"you_may_answer":true}"#,
                      via: transport)
        XCTAssertEqual(store.pendingDecisions.map(\.requestId), ["R1"],
                       "the primary's own path: the decision sheet presents it automatically")
        XCTAssertNil(store.hostedDecisions["kobe"])

        await deliver(#"{"type":"decision_resolved","host":"kobe","tag":"t1","request_id":"R1","resolution":"answered"}"#, via: transport)
        XCTAssertTrue(store.pendingDecisions.isEmpty)

        await deliver(#"{"type":"decision_request","host":"tokyo","tag":"t2","request_id":"R2","prompt":"Ship?","choices":[],"you_may_answer":true}"#,
                      via: transport)
        XCTAssertEqual(store.hostedDecisions["tokyo"]?.map(\.requestId), ["R2"], "another Mac stays a satellite")
        XCTAssertTrue(store.pendingDecisions.isEmpty)
    }
}
