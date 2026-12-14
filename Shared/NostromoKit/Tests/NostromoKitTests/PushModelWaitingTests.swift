// NostromoKit — PushModelWaitingTests.swift
//
// The phone's push model as it serves the "Waiting on you" list, over a fake transport and an injected
// clock:
//
//   - The primary's `push_waiting` is the truth, whether or not this phone asked: an unsolicited frame
//     updates what waits and the badge, and an item that is gone from a later frame is "just answered".
//   - A tapped notification goes where the operator can act: a fresh decision opens its card, a fresh
//     approval its session's card, a summary or a stale item the list; Mother and review open their own
//     screens. "Stale" is the primary's word (the notification says it withdraws its item, or the primary
//     answered and the item is not in it); before the primary has answered, nothing is known to be stale.

import XCTest
import Combine
@testable import NostromoKit

@MainActor
private final class WaitingTransport: DaemonTransport {
    let connectedSubject = CurrentValueSubject<Bool, Never>(false)
    let frames = PassthroughSubject<HostedServerMsg, Never>()
    private(set) var sent: [Data] = []

    var connected: Bool { connectedSubject.value }
    var connectedPublisher: AnyPublisher<Bool, Never> { connectedSubject.eraseToAnyPublisher() }
    var framePublisher: AnyPublisher<HostedServerMsg, Never> { frames.eraseToAnyPublisher() }
    var connectionStatePublisher: AnyPublisher<ConnectionState, Never> {
        Just(ConnectionState.connecting).eraseToAnyPublisher()
    }
    func start() {}
    func stop() {}
    func send(_ msg: some Encodable) { sent.append((try? JSONEncoder().encode(msg)) ?? Data()) }

    var sentTypes: [String] {
        sent.compactMap { (try? JSONSerialization.jsonObject(with: $0) as? [String: Any])?["type"] as? String }
    }
}

/// A clock the test moves by hand.
private final class TestClock {
    var now: Date
    init(_ now: Date) { self.now = now }
    func advance(_ seconds: TimeInterval) { now = now.addingTimeInterval(seconds) }
}

@MainActor
private func letMainLoopTurn() async {
    for _ in 0..<3 {
        await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
            RunLoop.main.perform { continuation.resume() }
        }
    }
}

// MARK: - Fixtures

private let t0 = Date(timeIntervalSince1970: 1_800_000_000)

private func decisionItem(_ ref: String = "dec-1", host: String = "tokyo", requestId: String? = "req-1",
                          mayAnswer: Bool = true) -> PushWaitingItemWire {
    PushWaitingItemWire(itemRef: ref, kind: .decision, host: host, ref: nil, mayAnswer: mayAnswer,
                        agentClass: "claudia", since: t0, requestId: requestId)
}

private func approvalItem(_ ref: String = "app-1", host: String = "sendai") -> PushWaitingItemWire {
    PushWaitingItemWire(itemRef: ref, kind: .approval, host: host, ref: nil, mayAnswer: true, tag: "claudia-7f3a9c")
}

private func motherItem(_ ref: String = "job-1", host: String = "kobe") -> PushWaitingItemWire {
    PushWaitingItemWire(itemRef: ref, kind: .mother, host: host, ref: "Job 3f9a1c2e")
}

private func reviewItem(_ ref: String = "pr-1", host: String = "kobe") -> PushWaitingItemWire {
    PushWaitingItemWire(itemRef: ref, kind: .review, host: host, ref: "PR #4821")
}

private func payload(_ kind: PushPayload.Kind, item: String, host: String = "tokyo",
                     resolved: Bool = false) -> PushPayload {
    PushPayload(item: item, kind: kind, host: host, ref: nil, resolved: resolved)
}

// MARK: - The model

@MainActor
final class PushModelWaitingTests: XCTestCase {

    private let clock = TestClock(t0)

    private func make() async -> (PushModel, WaitingTransport) {
        let transport = WaitingTransport()
        let clock = self.clock
        let model = PushModel(transport: transport, reconcileTimeout: 5, now: { clock.now })
        await letMainLoopTurn()
        return (model, transport)
    }

    private func deliver(_ items: [PushWaitingItemWire], badge: Int? = nil, via transport: WaitingTransport) async {
        transport.frames.send(HostedServerMsg(host: nil, msg: .pushWaiting(items: items, badge: badge ?? items.count)))
        await letMainLoopTurn()
    }

    private func list(_ model: PushModel, after seconds: TimeInterval = 0) -> WaitingList {
        WaitingList.make(waiting: model.waiting, departed: model.departed, now: clock.now.addingTimeInterval(seconds))
    }

    // MARK: - push_waiting is the truth

    func testNothingIsKnownToWaitUntilThePrimaryHasAnswered() async {
        let (model, _) = await make()
        XCTAssertFalse(model.hasWaiting)
        XCTAssertTrue(model.waiting.isEmpty)
        XCTAssertEqual(model.badge, 0)
        XCTAssertTrue(model.departed.isEmpty)
    }

    func testAnUnsolicitedPushWaitingUpdatesWhatWaitsAndTheBadge() async {
        let (model, transport) = await make()
        let items = [decisionItem(), approvalItem(), motherItem()]
        await deliver(items, via: transport)   // this phone never asked
        XCTAssertFalse(transport.sentTypes.contains("push_waiting"), "this was not a reply to anything we sent")
        XCTAssertTrue(model.hasWaiting)
        XCTAssertEqual(model.waiting, items)
        XCTAssertEqual(model.badge, 3)
    }

    func testTheBadgeIsWhateverThePrimaryCountedAndTheListCountsTheSameItems() async {
        let (model, transport) = await make()
        await deliver([decisionItem(), approvalItem(), motherItem(), reviewItem()], via: transport)
        XCTAssertEqual(list(model).count, model.badge)
        XCTAssertEqual(TabBadges.queue(waiting: model.waiting), model.badge)
    }

    func testALaterFrameReplacesWhatWaitsRatherThanAddingToIt() async {
        let (model, transport) = await make()
        await deliver([decisionItem(), approvalItem()], via: transport)
        await deliver([approvalItem()], via: transport)
        XCTAssertEqual(model.waiting.map(\.itemRef), ["app-1"])
        XCTAssertEqual(model.badge, 1)
    }

    func testAFrameFromASatelliteHostIsNotThePrimarysAnswer() async {
        let (model, transport) = await make()
        transport.frames.send(HostedServerMsg(host: "kobe", msg: .pushWaiting(items: [decisionItem()], badge: 1)))
        await letMainLoopTurn()
        XCTAssertFalse(model.hasWaiting)
        XCTAssertTrue(model.waiting.isEmpty)
    }

    // MARK: - Just answered

    func testAnItemThatLeavesALaterFrameIsHeldAsDepartedAtTheTimeItLeft() async {
        let (model, transport) = await make()
        await deliver([decisionItem(), approvalItem()], via: transport)
        clock.advance(90)
        await deliver([approvalItem()], via: transport)

        XCTAssertEqual(model.departed.map(\.item.itemRef), ["dec-1"])
        XCTAssertEqual(model.departed.first?.at, clock.now)
        XCTAssertEqual(list(model, after: 10).ended.map(\.itemRef), ["dec-1"])
        XCTAssertEqual(list(model, after: 10).count, 1, "the badge no longer counts it")
    }

    func testTheFirstFrameOnALinkInventsNoDepartures() async {
        let (model, transport) = await make()
        await deliver([decisionItem()], via: transport)
        XCTAssertTrue(model.departed.isEmpty)
        XCTAssertTrue(list(model).ended.isEmpty)
    }

    func testAnItemThatLeftIsGoneFromJustAnsweredTenMinutesLater() async {
        let (model, transport) = await make()
        await deliver([decisionItem()], via: transport)
        await deliver([], via: transport)
        XCTAssertEqual(list(model, after: 599).ended.map(\.itemRef), ["dec-1"])
        XCTAssertTrue(list(model, after: 600).ended.isEmpty)
    }

    func testAnItemThatWaitsAgainIsNoLongerJustAnswered() async {
        let (model, transport) = await make()
        await deliver([decisionItem()], via: transport)
        await deliver([], via: transport)
        XCTAssertFalse(model.departed.isEmpty)
        await deliver([decisionItem()], via: transport)
        XCTAssertTrue(model.departed.isEmpty)
        XCTAssertTrue(list(model).ended.isEmpty)
        XCTAssertEqual(list(model).answerHere.map(\.itemRef), ["dec-1"])
    }

    func testAnItemThatLeftOnceIsNotRecordedTwiceByTheNextFrames() async {
        let (model, transport) = await make()
        await deliver([decisionItem()], via: transport)
        await deliver([], via: transport)
        let first = model.departed
        clock.advance(60)
        await deliver([], via: transport)
        XCTAssertEqual(model.departed, first, "it left once, at the time it left")
    }

    // MARK: - noteEnded: a stale item the phone never saw wait, and how the primary says it ended

    func testAStaleItemThePhoneNeverSawIsShownAsJustAnsweredWithHowItEnded() async {
        let (model, transport) = await make()
        await deliver([], via: transport)
        let ended = PushEndedWire(how: .answered, byDevice: "Ada's iPad", at: t0.addingTimeInterval(-30))
        let detail = PushDetailWire(itemRef: "dec-9", waiting: false, text: nil, host: "tokyo",
                                    requestId: "req-9", ended: ended)

        model.noteEnded(payload: payload(.decision, item: "dec-9"), detail: detail)

        let shown = list(model).ended
        XCTAssertEqual(shown.map(\.itemRef), ["dec-9"])
        XCTAssertEqual(shown.first?.how, "Answered from Ada's iPad")
        XCTAssertEqual(shown.first?.host, "tokyo")
    }

    func testAnItemThatStillWaitsIsNeverShownAsJustAnswered() async {
        let (model, transport) = await make()
        await deliver([decisionItem()], via: transport)
        model.noteEnded(payload: payload(.decision, item: "dec-1"), detail: nil)
        XCTAssertTrue(model.departed.isEmpty)
        XCTAssertTrue(list(model).ended.isEmpty)
    }

    func testNotingAnEndingForAnItemTheListAlreadyHeldKeepsOneEntryWithWhatItKnew() async {
        let (model, transport) = await make()
        await deliver([decisionItem()], via: transport)
        clock.advance(30)
        await deliver([], via: transport)
        let leftAt = clock.now
        clock.advance(60)

        let ended = PushEndedWire(how: .timedOut, at: leftAt)
        let detail = PushDetailWire(itemRef: "dec-1", waiting: false, text: nil, host: "tokyo", ended: ended)
        model.noteEnded(payload: payload(.decision, item: "dec-1"), detail: detail)

        XCTAssertEqual(model.departed.count, 1)
        XCTAssertEqual(model.departed.first?.item.requestId, "req-1", "what the list knew of it is kept")
        XCTAssertEqual(list(model).ended.first?.how, "Timed out")
        XCTAssertEqual(list(model).ended.count, 1)
    }

    // MARK: - The routing table

    private let waitingDecision = decisionItem("dec-1", host: "tokyo", requestId: "req-1")
    private let waitingApproval = approvalItem("app-1", host: "sendai")

    func testASummaryAlwaysOpensTheListWithNothingHighlighted() {
        for (waiting, hasWaiting, resolved) in [([PushWaitingItemWire](), false, false), ([], true, false),
                                                ([decisionItem()], true, false), ([], true, true)] {
            XCTAssertEqual(PushModel.route(for: payload(.summary, item: "summary", host: "all", resolved: resolved),
                                           waiting: waiting, hasWaiting: hasWaiting),
                           .list(highlight: nil), "waiting \(waiting.count), reconciled \(hasWaiting), resolved \(resolved)")
        }
    }

    func testAFreshDecisionOpensItsCard() {
        let route = PushModel.route(for: payload(.decision, item: "dec-1", host: "tokyo"),
                                    waiting: [waitingDecision], hasWaiting: true)
        XCTAssertEqual(route, .decision(host: "tokyo", requestId: "req-1"))
    }

    func testAStaleDecisionOpensTheListHighlightingIt() {
        // Withdrawn by the notification itself while the primary still lists it.
        XCTAssertEqual(PushModel.route(for: payload(.decision, item: "dec-1", resolved: true),
                                       waiting: [waitingDecision], hasWaiting: true),
                       .list(highlight: "dec-1"))
        // Answered elsewhere: the primary answered and the item is not in it.
        XCTAssertEqual(PushModel.route(for: payload(.decision, item: "dec-1"), waiting: [], hasWaiting: true),
                       .list(highlight: "dec-1"))
        XCTAssertEqual(PushModel.route(for: payload(.decision, item: "dec-1"),
                                       waiting: [approvalItem()], hasWaiting: true),
                       .list(highlight: "dec-1"))
    }

    func testADecisionBeforeThePrimaryHasAnsweredOpensItsOwnScreen() {
        XCTAssertEqual(PushModel.route(for: payload(.decision, item: "dec-1"), waiting: [], hasWaiting: false),
                       .itemSheet)
    }

    func testAFreshApprovalOpensItsSessionCard() {
        XCTAssertEqual(PushModel.route(for: payload(.approval, item: "app-1", host: "sendai"),
                                       waiting: [waitingApproval], hasWaiting: true), .approval)
    }

    func testAStaleApprovalOpensTheListHighlightingIt() {
        XCTAssertEqual(PushModel.route(for: payload(.approval, item: "app-1", host: "sendai", resolved: true),
                                       waiting: [waitingApproval], hasWaiting: true), .list(highlight: "app-1"))
        XCTAssertEqual(PushModel.route(for: payload(.approval, item: "app-1", host: "sendai", resolved: true),
                                       waiting: [], hasWaiting: false), .list(highlight: "app-1"),
                       "a withdrawal is stale however the link is")
        XCTAssertEqual(PushModel.route(for: payload(.approval, item: "app-1", host: "sendai"),
                                       waiting: [], hasWaiting: true), .list(highlight: "app-1"))
    }

    func testAnApprovalBeforeThePrimaryHasAnsweredKeepsItsOwnRoute() {
        XCTAssertEqual(PushModel.route(for: payload(.approval, item: "app-1", host: "sendai"),
                                       waiting: [], hasWaiting: false), .approval)
    }

    func testAMotherJobAndAReviewAlwaysOpenTheirOwnScreen() {
        for kind in [PushPayload.Kind.mother, .review] {
            let item = kind == .mother ? motherItem("it-1") : reviewItem("it-1")
            let cases: [(waiting: [PushWaitingItemWire], hasWaiting: Bool, resolved: Bool)] = [
                ([item], true, false),      // fresh
                ([], true, false),          // stale: gone from the primary's answer
                ([item], true, true),       // stale: withdrawn
                ([], false, false),         // the primary has not answered yet
            ]
            for c in cases {
                XCTAssertEqual(PushModel.route(for: payload(kind, item: "it-1", host: "kobe", resolved: c.resolved),
                                               waiting: c.waiting, hasWaiting: c.hasWaiting),
                               .itemSheet, "\(kind) waiting \(c.waiting.count) reconciled \(c.hasWaiting) resolved \(c.resolved)")
            }
        }
    }

    // MARK: - tap(_:) sets what the app is waiting to open

    private func untouched(_ model: PushModel, except keep: String) -> Bool {
        (keep == "decision" || model.decisionTapped == nil)
            && (keep == "approval" || model.approvalTapped == nil)
            && (keep == "list" || (!model.listRequested && model.highlighted == nil))
            && (keep == "sheet" || model.tapped == nil)
    }

    func testTappingAFreshDecisionOpensItsCardAndNothingElse() async {
        let (model, transport) = await make()
        await deliver([decisionItem("dec-1", host: "tokyo", requestId: "req-1")], via: transport)
        model.tap(payload(.decision, item: "dec-1", host: "tokyo"))
        XCTAssertEqual(model.decisionTapped, PushModel.DecisionTap(host: "tokyo", requestId: "req-1"))
        XCTAssertTrue(untouched(model, except: "decision"))
    }

    func testTappingAFreshApprovalRoutesItThroughTheApprovalRoute() async {
        let (model, transport) = await make()
        await deliver([approvalItem()], via: transport)
        let tapped = payload(.approval, item: "app-1", host: "sendai")
        model.tap(tapped)
        XCTAssertEqual(model.approvalTapped, tapped)
        XCTAssertTrue(untouched(model, except: "approval"))
    }

    func testTappingASummaryAsksForTheListWithNothingHighlighted() async {
        let (model, transport) = await make()
        await deliver([decisionItem()], via: transport)
        model.tap(payload(.summary, item: "summary", host: "all"))
        XCTAssertTrue(model.listRequested)
        XCTAssertNil(model.highlighted)
        XCTAssertTrue(model.departed.isEmpty)
        XCTAssertTrue(untouched(model, except: "list"))
    }

    func testTappingAMotherJobOrAReviewOpensItsScreenWhateverTheLinkSays() async {
        let (model, transport) = await make()
        await deliver([], via: transport)
        let job = payload(.mother, item: "job-1", host: "kobe")
        model.tap(job)
        XCTAssertEqual(model.tapped, job)
        XCTAssertTrue(untouched(model, except: "sheet"))

        model.tapped = nil
        let pr = payload(.review, item: "pr-1", host: "kobe", resolved: true)
        model.tap(pr)
        XCTAssertEqual(model.tapped, pr)
        XCTAssertTrue(untouched(model, except: "sheet"))
    }

    func testTappingAStaleDecisionOpensTheListAndHoldsTheItemUnderJustAnswered() async {
        let (model, transport) = await make()
        await deliver([], via: transport)   // the primary answered: nothing waits
        model.tap(payload(.decision, item: "dec-1", host: "tokyo"))

        XCTAssertTrue(model.listRequested)
        XCTAssertEqual(model.highlighted, "dec-1")
        XCTAssertEqual(model.departed.map(\.item.itemRef), ["dec-1"])
        XCTAssertEqual(model.departed.first?.item.host, "tokyo")
        XCTAssertEqual(list(model, after: 1).ended.map(\.itemRef), ["dec-1"])
        XCTAssertNil(model.decisionTapped, "a stale decision opens no card")
        XCTAssertNil(model.tapped)
        XCTAssertNil(model.approvalTapped)
    }

    func testTappingAStaleApprovalOpensTheListAndHoldsTheItemUnderJustAnswered() async {
        let (model, transport) = await make()
        await deliver([], via: transport)
        model.tap(payload(.approval, item: "app-1", host: "sendai"))

        XCTAssertTrue(model.listRequested)
        XCTAssertEqual(model.highlighted, "app-1")
        XCTAssertEqual(model.departed.map(\.item.itemRef), ["app-1"])
        XCTAssertNil(model.approvalTapped, "a stale approval opens no card")
        XCTAssertEqual(list(model, after: 1).ended.first?.how, "Ended on sendai")
    }

    func testTappingAWithdrawalAsksForTheListEvenIfThePrimaryStillListsTheItem() async {
        let (model, transport) = await make()
        await deliver([approvalItem()], via: transport)
        model.tap(payload(.approval, item: "app-1", host: "sendai", resolved: true))
        XCTAssertTrue(model.listRequested)
        XCTAssertEqual(model.highlighted, "app-1")
        XCTAssertNil(model.approvalTapped)
        XCTAssertEqual(list(model).count, 1, "it is still waiting as far as the primary says")
    }

    func testTappingAStaleItemTheListAlreadyHeldDoesNotDuplicateItOrLoseItsText() async {
        let (model, transport) = await make()
        await deliver([decisionItem()], via: transport)
        await deliver([], via: transport)
        let leftAt = clock.now
        clock.advance(120)

        model.tap(payload(.decision, item: "dec-1", host: "tokyo"))

        XCTAssertEqual(model.departed.count, 1)
        XCTAssertEqual(model.departed.first?.at, leftAt, "it left when the primary said so, not when it was tapped")
        XCTAssertEqual(model.departed.first?.item.requestId, "req-1")
        XCTAssertEqual(model.highlighted, "dec-1")
    }

    func testBeforeThePrimaryAnswersADecisionTapOpensItsScreenAndAnApprovalItsCard() async {
        let (model, _) = await make()
        let decision = payload(.decision, item: "dec-1", host: "tokyo")
        model.tap(decision)
        XCTAssertEqual(model.tapped, decision)
        XCTAssertFalse(model.listRequested)
        XCTAssertTrue(model.departed.isEmpty, "nothing is known to be stale yet")

        model.tapped = nil
        let approval = payload(.approval, item: "app-1", host: "sendai")
        model.tap(approval)
        XCTAssertEqual(model.approvalTapped, approval)
        XCTAssertNil(model.tapped)
    }
}
