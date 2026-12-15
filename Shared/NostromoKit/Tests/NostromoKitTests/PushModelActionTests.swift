// NostromoKit — PushModelActionTests.swift
//
// Which button of a notification was tapped, and where the app goes (N1):
//   - "Answer…" on a decision is a tap on that decision: its card when the primary says it waits, the
//     list or a question to the primary when it does not;
//   - "Deny" on an approval that still waits only asks the app to PRESENT the Deny-only confirm
//     (`denyRequested`). It sends nothing: no Act frame leaves the phone from the action itself, so a tap that
//     came from a paired watch cannot answer anything;
//   - "Deny" on an approval that has been resolved is the default tap (the list);
//   - no action is the default tap, unchanged.

import XCTest
import Combine
@testable import NostromoKit

@MainActor
private final class ActionTransport: DaemonTransport {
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

    var detailQuestions: [String] {
        sent.compactMap { (try? JSONSerialization.jsonObject(with: $0) as? [String: Any]) }
            .filter { $0["type"] as? String == "push_detail" }
            .compactMap { $0["item_ref"] as? String }
    }
}

@MainActor
private func letMainLoopTurn() async {
    for _ in 0..<3 {
        await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
            RunLoop.main.perform { continuation.resume() }
        }
    }
}

private let t0 = Date(timeIntervalSince1970: 1_800_000_000)

private func decisionItem(_ ref: String = "dec-1", host: String = "tokyo", requestId: String? = "req-1") -> PushWaitingItemWire {
    PushWaitingItemWire(itemRef: ref, kind: .decision, host: host, ref: nil, mayAnswer: true,
                        agentClass: "claudia", since: t0, requestId: requestId)
}

private func approvalItem(_ ref: String = "app-1", host: String = "sendai") -> PushWaitingItemWire {
    PushWaitingItemWire(itemRef: ref, kind: .approval, host: host, ref: nil, mayAnswer: true, tag: "claudia-7f3a9c")
}

private func payload(_ kind: PushPayload.Kind, item: String, host: String = "tokyo",
                     resolved: Bool = false) -> PushPayload {
    PushPayload(item: item, kind: kind, host: host, ref: nil, resolved: resolved)
}

@MainActor
final class PushModelActionTests: XCTestCase {

    private func make() async -> (PushModel, ActionTransport) {
        let transport = ActionTransport()
        let model = PushModel(transport: transport, reconcileTimeout: 5, detailTimeout: 60,
                              highlightDuration: 60, now: { t0 })
        await letMainLoopTurn()
        return (model, transport)
    }

    private func deliver(_ items: [PushWaitingItemWire], via transport: ActionTransport) async {
        transport.frames.send(HostedServerMsg(host: nil, msg: .pushWaiting(items: items, badge: items.count)))
        await letMainLoopTurn()
    }

    private func connect(_ transport: ActionTransport) async {
        transport.connectedSubject.send(true)
        await letMainLoopTurn()
    }

    /// Nothing the app would act on is set.
    private func assertNothingOpening(_ model: PushModel, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertNil(model.decisionTapped, file: file, line: line)
        XCTAssertNil(model.approvalTapped, file: file, line: line)
        XCTAssertNil(model.denyRequested, file: file, line: line)
        XCTAssertNil(model.tapped, file: file, line: line)
        XCTAssertFalse(model.listRequested, file: file, line: line)
        XCTAssertNil(model.highlighted, file: file, line: line)
    }

    private func assertNoActFrameSent(_ transport: ActionTransport, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertFalse(transport.sentTypes.contains { $0.hasPrefix("device_act") },
                       "no Act frame is sent by the action: \(transport.sentTypes)", file: file, line: line)
        XCTAssertFalse(transport.sentTypes.contains("device_act_approve"), file: file, line: line)
    }

    // MARK: - Answer…

    func testAnswerOnALiveDecisionOpensItsCardLikeATap() async {
        let (model, transport) = await make()
        await deliver([decisionItem("dec-1", host: "tokyo", requestId: "req-1")], via: transport)
        XCTAssertTrue(model.hasWaiting)

        model.tap(payload(.decision, item: "dec-1", host: "tokyo"), action: .answer)

        XCTAssertEqual(model.decisionTapped, PushModel.DecisionTap(host: "tokyo", requestId: "req-1"))
        XCTAssertNil(model.denyRequested)
        XCTAssertNil(model.approvalTapped)
        XCTAssertNil(model.tapped)
        XCTAssertFalse(model.listRequested)
        assertNoActFrameSent(transport)
    }

    func testAnswerOnADecisionThatWasWithdrawnOpensTheListAndNotACard() async {
        let (model, transport) = await make()
        await connect(transport)
        await deliver([], via: transport)   // the primary answered: nothing waits

        model.tap(payload(.decision, item: "dec-1", host: "tokyo", resolved: true), action: .answer)

        XCTAssertTrue(model.listRequested)
        XCTAssertEqual(model.highlighted, "dec-1")
        XCTAssertNil(model.decisionTapped, "a stale decision opens no card")
        XCTAssertNil(model.denyRequested)
    }

    func testAnswerOnADecisionThePrimaryHasNotConfirmedAsksThePrimaryAndOpensNothingYet() async {
        let (model, transport) = await make()
        await connect(transport)
        await deliver([], via: transport)

        model.tap(payload(.decision, item: "dec-1", host: "tokyo"), action: .answer)

        XCTAssertEqual(transport.detailQuestions, ["dec-1"], "the same question a plain tap asks")
        assertNothingOpening(model)
    }

    func testAnswerBehavesExactlyAsATapDoesOnTheSameState() async {
        // One model per route, in the same state, tapped the two ways.
        for resolved in [false, true] {
            let (viaTap, tapTransport) = await make()
            let (viaAction, actionTransport) = await make()
            for (model, transport) in [(viaTap, tapTransport), (viaAction, actionTransport)] {
                await connect(transport)
                await deliver([decisionItem("dec-1", host: "tokyo", requestId: "req-1")], via: transport)
            }
            let pushed = payload(.decision, item: "dec-1", host: "tokyo", resolved: resolved)

            viaTap.tap(pushed)
            viaAction.tap(pushed, action: .answer)

            XCTAssertEqual(viaAction.decisionTapped, viaTap.decisionTapped, "resolved \(resolved)")
            XCTAssertEqual(viaAction.listRequested, viaTap.listRequested, "resolved \(resolved)")
            XCTAssertEqual(viaAction.highlighted, viaTap.highlighted, "resolved \(resolved)")
            XCTAssertEqual(viaAction.tapped, viaTap.tapped, "resolved \(resolved)")
            XCTAssertEqual(actionTransport.sentTypes, tapTransport.sentTypes, "resolved \(resolved)")
        }
    }

    // MARK: - Deny

    func testDenyOnAnApprovalThatWaitsAsksTheAppToPresentTheConfirmAndOpensNoCard() async {
        let (model, transport) = await make()
        await connect(transport)
        await deliver([approvalItem("app-1", host: "sendai")], via: transport)
        let sentBefore = transport.sentTypes
        let pushed = payload(.approval, item: "app-1", host: "sendai")

        model.tap(pushed, action: .deny)

        XCTAssertEqual(model.denyRequested, pushed)
        XCTAssertNil(model.approvalTapped, "the approval route (the chat) is not taken")
        XCTAssertNil(model.decisionTapped)
        XCTAssertNil(model.tapped)
        XCTAssertFalse(model.listRequested)
        XCTAssertEqual(transport.sentTypes, sentBefore, "nothing at all is sent by the action")
        assertNoActFrameSent(transport)
    }

    func testDenyBeforeThePrimaryHasSaidWhatWaitsStillOnlyPresentsTheConfirmAndSendsNothing() async {
        let (model, transport) = await make()   // a cold launch by the action: nothing known yet
        let pushed = payload(.approval, item: "app-1", host: "sendai")

        model.tap(pushed, action: .deny)

        XCTAssertEqual(model.denyRequested, pushed)
        XCTAssertNil(model.approvalTapped)
        assertNoActFrameSent(transport)
        XCTAssertTrue(transport.sent.isEmpty)
    }

    func testDenyOnAnApprovalThatWasResolvedIsTheDefaultTapAndPresentsNoConfirm() async {
        let (model, transport) = await make()
        await deliver([approvalItem("app-1", host: "sendai")], via: transport)

        model.tap(payload(.approval, item: "app-1", host: "sendai", resolved: true), action: .deny)

        XCTAssertNil(model.denyRequested, "a withdrawn approval has nothing to deny")
        XCTAssertNil(model.approvalTapped)
        XCTAssertTrue(model.listRequested)
        XCTAssertEqual(model.highlighted, "app-1")
        assertNoActFrameSent(transport)
    }

    func testDenyOnAResolvedApprovalThePrimaryNoLongerListsOpensTheList() async {
        let (model, transport) = await make()
        await connect(transport)
        await deliver([], via: transport)

        model.tap(payload(.approval, item: "app-1", host: "sendai", resolved: true), action: .deny)

        XCTAssertNil(model.denyRequested)
        XCTAssertNil(model.approvalTapped)
        XCTAssertTrue(model.listRequested)
        XCTAssertEqual(model.highlighted, "app-1")
        assertNoActFrameSent(transport)
    }

    func testDenyOnANotificationThatIsNotAnApprovalIsTheDefaultTap() async {
        let (model, transport) = await make()
        await deliver([decisionItem("dec-1", host: "tokyo", requestId: "req-1")], via: transport)

        model.tap(payload(.decision, item: "dec-1", host: "tokyo"), action: .deny)

        XCTAssertNil(model.denyRequested, "only an approval has a Deny confirm")
        XCTAssertEqual(model.decisionTapped, PushModel.DecisionTap(host: "tokyo", requestId: "req-1"))
        assertNoActFrameSent(transport)
    }

    func testAnswerOnAnApprovalNeverPresentsADenyConfirm() async {
        let (model, transport) = await make()
        await deliver([approvalItem("app-1", host: "sendai")], via: transport)
        let pushed = payload(.approval, item: "app-1", host: "sendai")

        model.tap(pushed, action: .answer)

        XCTAssertNil(model.denyRequested)
        XCTAssertEqual(model.approvalTapped, pushed, "the default tap's route")
        assertNoActFrameSent(transport)
    }

    // MARK: - No action

    func testNoActionIsTheDefaultTapForAnApprovalAndNeverPresentsADenyConfirm() async {
        let (model, transport) = await make()
        await deliver([approvalItem("app-1", host: "sendai")], via: transport)
        let pushed = payload(.approval, item: "app-1", host: "sendai")

        model.tap(pushed, action: nil)

        XCTAssertEqual(model.approvalTapped, pushed)
        XCTAssertNil(model.denyRequested)
        XCTAssertNil(model.decisionTapped)
        assertNoActFrameSent(transport)
    }

    func testNoActionOnADecisionOpensItsCardAsBefore() async {
        let (model, transport) = await make()
        await deliver([decisionItem("dec-1", host: "tokyo", requestId: "req-1")], via: transport)

        model.tap(payload(.decision, item: "dec-1", host: "tokyo"), action: nil)

        XCTAssertEqual(model.decisionTapped, PushModel.DecisionTap(host: "tokyo", requestId: "req-1"))
        XCTAssertNil(model.denyRequested)
    }

    func testNoActionOnASummaryOpensTheList() async {
        let (model, transport) = await make()
        await deliver([decisionItem()], via: transport)

        model.tap(payload(.summary, item: "summary", host: "all"), action: nil)

        XCTAssertTrue(model.listRequested)
        XCTAssertNil(model.denyRequested)
        XCTAssertNil(model.highlighted)
    }

    func testTheDefaultTapAloneNeverPresentsADenyConfirm() async {
        let (model, transport) = await make()
        await deliver([approvalItem("app-1", host: "sendai")], via: transport)

        model.tap(payload(.approval, item: "app-1", host: "sendai"))

        XCTAssertNil(model.denyRequested)
        XCTAssertNotNil(model.approvalTapped)
    }
}
