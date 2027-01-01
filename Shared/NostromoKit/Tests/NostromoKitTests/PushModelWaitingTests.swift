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

    private func make(detailTimeout: TimeInterval = 60, highlightDuration: TimeInterval = 60)
        async -> (PushModel, WaitingTransport) {
        let transport = WaitingTransport()
        let clock = self.clock
        let model = PushModel(transport: transport, reconcileTimeout: 5, detailTimeout: detailTimeout,
                              highlightDuration: highlightDuration, now: { clock.now })
        await letMainLoopTurn()
        return (model, transport)
    }

    private func deliver(_ items: [PushWaitingItemWire], badge: Int? = nil, via transport: WaitingTransport) async {
        transport.frames.send(HostedServerMsg(host: nil, msg: .pushWaiting(items: items, badge: badge ?? items.count)))
        await letMainLoopTurn()
    }

    /// The primary's `push_detail` answer, as the link delivers it.
    private func answer(_ detail: PushDetailWire, via transport: WaitingTransport) async {
        transport.frames.send(HostedServerMsg(host: nil, msg: .pushDetail(detail)))
        await letMainLoopTurn()
    }

    private func connect(_ transport: WaitingTransport) async {
        transport.connectedSubject.send(true)
        await letMainLoopTurn()
    }

    private func disconnect(_ transport: WaitingTransport) async {
        transport.connectedSubject.send(false)
        await letMainLoopTurn()
    }

    private func detailQuestions(_ transport: WaitingTransport) -> [String] {
        transport.sent.compactMap { (try? JSONSerialization.jsonObject(with: $0) as? [String: Any]) }
            .filter { $0["type"] as? String == "push_detail" }
            .compactMap { $0["item_ref"] as? String }
    }

    private func list(_ model: PushModel, after seconds: TimeInterval = 0) -> WaitingList {
        WaitingList.make(waiting: model.waiting, departed: model.departed, now: clock.now.addingTimeInterval(seconds))
    }

    /// Sessions + Queue + Perri: every waiting item has exactly one home tab.
    private func threeBadgeSum(_ model: PushModel) -> Int {
        TabBadges.sessions(waiting: model.waiting) + TabBadges.queue(waiting: model.waiting)
            + TabBadges.perri(waiting: model.waiting)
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
        XCTAssertEqual(threeBadgeSum(model), model.badge)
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
        XCTAssertEqual(shown.first?.how, named("Answered from ", "Ada's iPad"))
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
    }

    func testADecisionTheLinkDoesNotListIsAskedAboutNeverAssumedStale() {
        // Not in the primary's answer, or no answer on this link yet (the phone's list may be old).
        XCTAssertEqual(PushModel.route(for: payload(.decision, item: "dec-1"), waiting: [], hasWaiting: true), .ask)
        XCTAssertEqual(PushModel.route(for: payload(.decision, item: "dec-1"),
                                       waiting: [approvalItem()], hasWaiting: true), .ask)
        XCTAssertEqual(PushModel.route(for: payload(.decision, item: "dec-1"), waiting: [], hasWaiting: false), .ask)
        XCTAssertEqual(PushModel.route(for: payload(.decision, item: "dec-1"),
                                       waiting: [waitingDecision], hasWaiting: false), .ask,
                       "an old list from a link that dropped is not the primary's word")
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
    }

    func testAnApprovalTheLinkDoesNotListIsAskedAbout() {
        for hasWaiting in [true, false] {
            XCTAssertEqual(PushModel.route(for: payload(.approval, item: "app-1", host: "sendai"),
                                           waiting: [], hasWaiting: hasWaiting), .ask, "reconciled \(hasWaiting)")
        }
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

    func testTappingADecisionTheListDoesNotHoldAsksThePrimaryAndOpensNothingYet() async {
        let (model, transport) = await make()
        await connect(transport)
        await deliver([], via: transport)
        model.tap(payload(.decision, item: "dec-1", host: "tokyo"))
        XCTAssertEqual(detailQuestions(transport), ["dec-1"])
        XCTAssertTrue(untouched(model, except: "none"), "nothing opens until the primary answers")
        XCTAssertTrue(model.departed.isEmpty)
    }

    func testAStaleDecisionTheDaemonSaysEndedOpensTheListWithHowItEnded() async {
        let (model, transport) = await make()
        await connect(transport)
        await deliver([], via: transport)   // the primary answered: nothing waits
        model.tap(payload(.decision, item: "dec-1", host: "tokyo"))
        let ended = PushEndedWire(how: .answered, byDevice: "Ada's iPad", at: clock.now.addingTimeInterval(-20))
        await answer(PushDetailWire(itemRef: "dec-1", waiting: false, text: nil, host: "tokyo",
                                    requestId: "req-1", ended: ended), via: transport)

        XCTAssertTrue(model.listRequested)
        XCTAssertEqual(model.highlighted, "dec-1")
        XCTAssertNil(model.decisionTapped, "a stale decision opens no card")
        XCTAssertNil(model.tapped)
        XCTAssertEqual(list(model).ended.map(\.itemRef), ["dec-1"])
        XCTAssertEqual(list(model).ended.first?.how, named("Answered from ", "Ada's iPad"),
                       "how it ended is the daemon's word, from push_detail.ended")
        XCTAssertEqual(list(model).ended.first?.host, "tokyo")
    }

    func testADecisionTheDaemonSaysEndedWithoutSayingHowIsJustNoLongerWaiting() async {
        let (model, transport) = await make()
        await connect(transport)
        await deliver([], via: transport)
        model.tap(payload(.decision, item: "dec-1", host: "tokyo"))
        await answer(PushDetailWire(itemRef: "dec-1", waiting: false, text: nil, host: nil), via: transport)
        XCTAssertTrue(model.listRequested)
        XCTAssertEqual(list(model).ended.first?.how, "No longer waiting")
    }

    func testAStaleApprovalTheDaemonSaysEndedOpensTheListWithHowItEnded() async {
        let (model, transport) = await make()
        await connect(transport)
        await deliver([], via: transport)
        model.tap(payload(.approval, item: "app-1", host: "sendai"))
        XCTAssertNil(model.approvalTapped)
        let ended = PushEndedWire(how: .timedOut, at: clock.now.addingTimeInterval(-5))
        await answer(PushDetailWire(itemRef: "app-1", waiting: false, text: nil, host: "sendai", ended: ended),
                     via: transport)

        XCTAssertTrue(model.listRequested)
        XCTAssertEqual(model.highlighted, "app-1")
        XCTAssertNil(model.approvalTapped, "a stale approval opens no card")
        XCTAssertEqual(list(model).ended.first?.how, "Timed out")
    }

    func testADecisionTheDaemonSaysStillWaitsOpensItsCard() async {
        let (model, transport) = await make()
        await connect(transport)
        await deliver([], via: transport)
        model.tap(payload(.decision, item: "dec-new", host: "tokyo"))
        await answer(PushDetailWire(itemRef: "dec-new", waiting: true, text: nil, host: "tokyo",
                                    mayAnswer: true, requestId: "req-new"), via: transport)
        XCTAssertEqual(model.decisionTapped, PushModel.DecisionTap(host: "tokyo", requestId: "req-new"))
        XCTAssertFalse(model.listRequested)
        XCTAssertTrue(model.departed.isEmpty)
    }

    func testAnApprovalTheDaemonSaysStillWaitsRoutesThroughTheApprovalRoute() async {
        let (model, transport) = await make()
        await connect(transport)
        await deliver([], via: transport)
        let tapped = payload(.approval, item: "app-new", host: "sendai")
        model.tap(tapped)
        await answer(PushDetailWire(itemRef: "app-new", waiting: true, text: nil, host: "sendai", mayAnswer: true),
                     via: transport)
        XCTAssertEqual(model.approvalTapped, tapped)
        XCTAssertFalse(model.listRequested)
        XCTAssertTrue(model.departed.isEmpty)
    }

    // The reported case: a notification for a NEW decision, tapped after the app sat in the background.

    func testANewDecisionTappedAfterTheLinkDroppedOpensItsCardAndLeavesNoFalseEntry() async {
        let (model, transport) = await make()
        await connect(transport)
        await deliver([], via: transport)       // the last list the phone saw: empty
        await disconnect(transport)             // the app goes to the background
        XCTAssertFalse(model.hasWaiting, "the old list is not the primary's word on a new link")

        model.tap(payload(.decision, item: "dec-new", host: "tokyo"))   // a notification that arrived since
        XCTAssertTrue(model.departed.isEmpty, "a new item is not assumed to be stale")
        XCTAssertFalse(model.listRequested)

        await connect(transport)                // the app comes back
        XCTAssertEqual(detailQuestions(transport), ["dec-new"], "the primary is asked on the new link")
        await deliver([decisionItem("dec-new", host: "tokyo", requestId: "req-new")], via: transport)

        XCTAssertEqual(model.decisionTapped, PushModel.DecisionTap(host: "tokyo", requestId: "req-new"))
        XCTAssertFalse(model.listRequested)
        XCTAssertNil(model.tapped)
        XCTAssertTrue(model.departed.isEmpty)
        let shown = list(model)
        XCTAssertTrue(shown.ended.isEmpty, "no \"Just answered\" entry")
        XCTAssertEqual(shown.answerHere.map(\.itemRef), ["dec-new"], "the item appears once")
    }

    func testANewDecisionTappedAfterTheLinkDroppedIsAlsoSettledByTheDaemonsAnswer() async {
        let (model, transport) = await make()
        await connect(transport)
        await deliver([], via: transport)
        await disconnect(transport)
        model.tap(payload(.decision, item: "dec-new", host: "tokyo"))
        await connect(transport)
        await answer(PushDetailWire(itemRef: "dec-new", waiting: true, text: nil, host: "tokyo",
                                    mayAnswer: true, requestId: "req-new"), via: transport)
        await deliver([decisionItem("dec-new", host: "tokyo", requestId: "req-new")], via: transport)
        XCTAssertEqual(model.decisionTapped, PushModel.DecisionTap(host: "tokyo", requestId: "req-new"))
        XCTAssertTrue(list(model).ended.isEmpty)
        XCTAssertEqual(list(model).answerHere.count, 1)
    }

    func testANewApprovalTappedAfterTheLinkDroppedRoutesThroughTheApprovalRouteAndLeavesNoFalseEntry() async {
        let (model, transport) = await make()
        await connect(transport)
        await deliver([], via: transport)
        await disconnect(transport)
        let tapped = payload(.approval, item: "app-new", host: "sendai")
        model.tap(tapped)
        XCTAssertTrue(model.departed.isEmpty)

        await connect(transport)
        await deliver([PushWaitingItemWire(itemRef: "app-new", kind: .approval, host: "sendai", ref: nil,
                                           mayAnswer: true, tag: "claudia-7f3a9c")], via: transport)

        XCTAssertEqual(model.approvalTapped, tapped)
        XCTAssertFalse(model.listRequested)
        XCTAssertTrue(model.departed.isEmpty)
        XCTAssertTrue(list(model).ended.isEmpty)
        XCTAssertEqual(list(model).answerHere.map(\.itemRef), ["app-new"])
    }

    func testAColdLaunchTapOnADecisionBeforeTheFirstPushWaitingOpensItsCardNotTheReadOnlyScreen() async {
        let (model, transport) = await make()
        model.tap(payload(.decision, item: "dec-1", host: "tokyo"))     // the app was launched by the tap
        XCTAssertNil(model.tapped, "never the read-only item screen")
        XCTAssertTrue(model.departed.isEmpty)

        await connect(transport)
        XCTAssertEqual(detailQuestions(transport), ["dec-1"])
        await answer(PushDetailWire(itemRef: "dec-1", waiting: true, text: nil, host: "tokyo",
                                    mayAnswer: true, requestId: "req-1"), via: transport)

        XCTAssertEqual(model.decisionTapped, PushModel.DecisionTap(host: "tokyo", requestId: "req-1"))
        XCTAssertNil(model.tapped)
        XCTAssertFalse(model.listRequested)
    }

    func testAColdLaunchTapOnAnApprovalWaitsForThePrimaryToo() async {
        let (model, transport) = await make()
        let tapped = payload(.approval, item: "app-1", host: "sendai")
        model.tap(tapped)
        XCTAssertNil(model.approvalTapped)
        await connect(transport)
        await answer(PushDetailWire(itemRef: "app-1", waiting: true, text: nil, host: "sendai", mayAnswer: true),
                     via: transport)
        XCTAssertEqual(model.approvalTapped, tapped)
    }

    func testWhenThePrimaryNeverAnswersADecisionOpensItsOwnScreenAndAnApprovalItsRoute() async {
        let (model, transport) = await make(detailTimeout: 0.05)
        await connect(transport)
        await deliver([], via: transport)
        await disconnect(transport)
        let decision = payload(.decision, item: "dec-1", host: "tokyo")
        let approval = payload(.approval, item: "app-1", host: "sendai")
        model.tap(decision)
        model.tap(approval)
        try? await Task.sleep(nanoseconds: 400_000_000)
        await letMainLoopTurn()
        XCTAssertEqual(model.tapped, decision)
        XCTAssertEqual(model.approvalTapped, approval)
        XCTAssertTrue(model.departed.isEmpty, "unreachable is not the same as ended")
        XCTAssertFalse(model.listRequested)
    }

    func testWhenThePrimaryAnsweredPushWaitingAndNeverAnswersPushDetailTheItemIsNoLongerWaiting() async {
        let (model, transport) = await make(detailTimeout: 0.05)
        await connect(transport)
        await deliver([], via: transport)
        model.tap(payload(.decision, item: "dec-1", host: "tokyo"))
        try? await Task.sleep(nanoseconds: 400_000_000)
        await letMainLoopTurn()
        XCTAssertTrue(model.listRequested)
        XCTAssertEqual(list(model).ended.first?.how, "No longer waiting")
    }

    func testAnAnswerForAnItemNobodyTappedChangesNothing() async {
        let (model, transport) = await make()
        await connect(transport)
        await deliver([], via: transport)
        await answer(PushDetailWire(itemRef: "x", waiting: false, text: nil, host: "tokyo"), via: transport)
        XCTAssertTrue(untouched(model, except: "none"))
        XCTAssertTrue(model.departed.isEmpty)
    }

    func testTappingAWithdrawalOfAnItemThePrimaryStillListsHighlightsTheLiveRow() async {
        let (model, transport) = await make()
        await deliver([approvalItem()], via: transport)
        model.tap(payload(.approval, item: "app-1", host: "sendai", resolved: true))
        XCTAssertTrue(model.listRequested)
        XCTAssertEqual(model.highlighted, "app-1")
        XCTAssertNil(model.approvalTapped)
        XCTAssertTrue(model.departed.isEmpty, "it is still waiting: no \"Just answered\" entry")
        let shown = list(model)
        XCTAssertEqual(shown.count, 1)
        XCTAssertTrue(shown.answerHere.map(\.itemRef).contains(model.highlighted ?? ""),
                      "the highlight points at a row that is on screen")
    }

    func testTappingAWithdrawalOfAnItemThePrimaryNoLongerListsOpensTheListAndLearnsHowItEnded() async {
        let (model, transport) = await make()
        await connect(transport)
        await deliver([], via: transport)
        model.tap(payload(.decision, item: "dec-1", host: "tokyo", resolved: true))
        XCTAssertTrue(model.listRequested)
        XCTAssertEqual(model.highlighted, "dec-1")
        XCTAssertEqual(list(model).ended.first?.how, "No longer waiting")
        let ended = PushEndedWire(how: .cancelled, at: clock.now.addingTimeInterval(-3))
        await answer(PushDetailWire(itemRef: "dec-1", waiting: false, text: nil, host: "tokyo", ended: ended),
                     via: transport)
        XCTAssertEqual(list(model).ended.map(\.itemRef), ["dec-1"])
        XCTAssertEqual(list(model).ended.first?.how, "Cancelled")
    }

    func testTappingAStaleItemTheListAlreadyHeldDoesNotDuplicateItOrLoseItsText() async {
        let (model, transport) = await make()
        await connect(transport)
        await deliver([decisionItem()], via: transport)
        await deliver([], via: transport)
        let leftAt = clock.now
        clock.advance(120)

        model.tap(payload(.decision, item: "dec-1", host: "tokyo"))
        await answer(PushDetailWire(itemRef: "dec-1", waiting: false, text: nil, host: "tokyo"), via: transport)

        XCTAssertEqual(model.departed.count, 1)
        XCTAssertEqual(model.departed.first?.at, leftAt, "it left when the primary said so, not when it was tapped")
        XCTAssertEqual(model.departed.first?.item.requestId, "req-1")
        XCTAssertEqual(model.highlighted, "dec-1")
    }

    func testTheHighlightClearsItselfAndAtTheNextTap() async {
        let (model, transport) = await make(highlightDuration: 0.05)
        await deliver([approvalItem()], via: transport)
        model.tap(payload(.approval, item: "app-1", host: "sendai", resolved: true))
        XCTAssertEqual(model.highlighted, "app-1")
        try? await Task.sleep(nanoseconds: 400_000_000)
        await letMainLoopTurn()
        XCTAssertNil(model.highlighted)

        let (other, otherTransport) = await make()
        await deliver([approvalItem()], via: otherTransport)
        other.tap(payload(.approval, item: "app-1", host: "sendai", resolved: true))
        other.tap(payload(.summary, item: "summary", host: "all"))
        XCTAssertNil(other.highlighted, "the next interaction clears it")
    }

    // MARK: - Items beyond the kinds this build knows

    func testAFrameWithAnUnknownKindGivesAListCountEqualToTheBadge() async {
        let (model, transport) = await make()
        let frame = (try? JSONSerialization.data(withJSONObject: [
            "type": "push_waiting", "badge": 2, "items": [
                ["item_ref": "d1", "kind": "decision", "host": "tokyo", "may_answer": true, "request_id": "r1"],
                ["item_ref": "n1", "kind": "somethingnew", "host": "tokyo"],
            ],
        ] as [String: Any])) ?? Data()
        guard case .pushWaiting(let items, let badge)? = ServerMsg.decodePushFrame(type_: "push_waiting", data: frame) else {
            return XCTFail("push_waiting did not decode")
        }
        await deliver(items, badge: badge, via: transport)
        XCTAssertEqual(model.badge, 2)
        XCTAssertEqual(list(model).count, model.badge)
        XCTAssertEqual(threeBadgeSum(model), model.badge)
        XCTAssertEqual(TabBadges.queue(waiting: model.waiting), 1, "the unknown kind lands on Queue")
    }

    // MARK: - Rows saved by an earlier run

    /// What the cache keeps: no request id, tag or permission to answer.
    private let savedDecision = PushWaitingItemWire(itemRef: "dec-1", kind: .decision, host: "mac-a", ref: nil, since: t0)
    private let savedJob = PushWaitingItemWire(itemRef: "job-1", kind: .mother, host: "mac-b", ref: "Job 0000aaaa")

    private func makeWithSaved() async -> (PushModel, WaitingTransport) {
        let transport = WaitingTransport()
        let clock = self.clock
        let model = PushModel(transport: transport, reconcileTimeout: 5, detailTimeout: 60, highlightDuration: 60,
                              saved: SavedWaiting(items: [savedDecision, savedJob], badge: 2), now: { clock.now })
        return (model, transport)
    }

    func testTheSavedRowsAndBadgeAreThereAtCreationButAreNotThePrimarysAnswer() async {
        let (model, _) = await makeWithSaved()
        XCTAssertEqual(model.waiting, [savedDecision, savedJob])   // before the main loop has turned
        XCTAssertEqual(model.badge, 2)
        XCTAssertFalse(model.hasWaiting)
        await letMainLoopTurn()
        XCTAssertEqual(model.badge, 2)
        XCTAssertFalse(model.hasWaiting)
        XCTAssertTrue(model.departed.isEmpty)
    }

    func testSavedRowsAreNotAnnouncedAsNewsUntilThePrimaryAnswers() async {
        let (model, transport) = await makeWithSaved()
        var heard: [(refs: [String], badge: Int)] = []
        let watch = model.$waiting.combineLatest(model.$badge).dropFirst()
            .sink { heard.append((refs: $0.0.map(\.itemRef), badge: $0.1)) }
        await letMainLoopTurn()
        await connect(transport)
        XCTAssertTrue(heard.isEmpty, "the app icon badge and delivered notifications are left alone: \(heard)")

        await deliver([motherItem("job-2")], via: transport)
        XCTAssertEqual(heard.last?.refs, ["job-2"])
        XCTAssertEqual(heard.last?.badge, 1)
        watch.cancel()
    }

    func testASavedRowGoneFromTheFirstAnswerIsNotJustAnsweredButLaterDeparturesAre() async {
        let (model, transport) = await makeWithSaved()
        await connect(transport)
        await deliver([motherItem("job-2")], via: transport)
        XCTAssertEqual(model.waiting.map(\.itemRef), ["job-2"])
        XCTAssertEqual(model.badge, 1)
        XCTAssertTrue(model.hasWaiting)
        XCTAssertTrue(model.departed.isEmpty, "this phone does not know when or whether a saved row ended")

        await deliver([], via: transport)
        XCTAssertEqual(model.departed.map(\.item.itemRef), ["job-2"])
    }

    func testTappingASavedDecisionAsksThePrimary() async {
        let (model, transport) = await makeWithSaved()
        await letMainLoopTurn()
        await connect(transport)
        model.tap(payload(.decision, item: "dec-1", host: "mac-a"))
        XCTAssertEqual(detailQuestions(transport), ["dec-1"])
        XCTAssertTrue(untouched(model, except: "none"), "nothing opens from a saved row")
        XCTAssertTrue(model.departed.isEmpty)
    }
}
