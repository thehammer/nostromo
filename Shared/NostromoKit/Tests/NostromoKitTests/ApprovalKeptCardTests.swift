// NostromoKit — ApprovalKeptCardTests.swift
//
// "What you allowed stays on screen." When the stall behind a card ends (its `approved` frame arrives)
// while THIS phone's answer is in flight or accepted, the card is kept, read-only, with its outcome
// ("Allowed from <device>"); in every other case it goes as before. The store and the answer's
// progress know each other exactly the way `DaemonStore.openHostedChat` wires them. What these guard,
// in BOTH orders of arrival (the stall's frame first, or the result first):
//   * an answer in flight or accepted keeps the card, and `currentApprovalCard` skips a card whose
//     stall ended, so a NEW waiting card is the current one while an old kept card remains;
//   * no answer from this phone: the stall ending removes the card;
//   * someone else answering first (or a refusal) lets the kept card go as soon as the progress changes.

import XCTest
@testable import NostromoKit

@MainActor
final class ApprovalKeptCardTests: XCTestCase {

    private struct Rig {
        let store: HostedChatStore
        let chatTransport: ChatFakeTransport
        let act: ActRig
        let actions: HostedChatActions
    }

    private let host = "kobe"

    /// A store and a `HostedChatActions` wired together as `DaemonStore.openHostedChat` wires them.
    private func makeRig() async -> Rig {
        let chatTransport = ChatFakeTransport()
        let scheduler = ChatTestScheduler()
        let store = HostedChatStore(host: host, tag: "cody-1", client: chatTransport, cache: nil,
                                    connected: true, hostPresent: true,
                                    now: { Date(timeIntervalSince1970: 1_800_000_000) },
                                    schedule: { delay, action in scheduler.schedule(delay, action) },
                                    wantsApprovalCards: { true }, layoutExecutor: .inline)
        store.open()
        let act = ActRig()
        act.putAtAct(hostsAccepted: [host])
        let actions = await act.makeActions(host: host, tag: "cody-1")
        actions.update(chatCurrent: true, gateOpen: true)
        store.keepsCard = { [weak actions] cardId in actions?.keepsCard(cardId: cardId) == true }
        actions.onApprovalProgress = { [weak store] in store?.pruneEndedCards() }
        actions.approvalSource = { [weak store] in (store?.approvalCards ?? [], store?.approvalsGate ?? .unknown) }
        actions.approvalCurrentCardId = { [weak store] in
            store.flatMap { ApprovalSequence.currentCardId(stalls: $0.stalls, waitingCards: $0.waitingApprovalCards, gate: $0.approvalsGate) }
        }
        return Rig(store: store, chatTransport: chatTransport, act: act, actions: actions)
    }

    private func deliver(_ object: [String: Any], _ rig: Rig) async throws {
        let data = try JSONSerialization.data(withJSONObject: object)
        rig.chatTransport.frames.send(ServerMsg.decodeHosted(from: data))
        await actPump()
    }

    private func deliverGateOpen(_ rig: Rig) async throws {
        try await deliver(["type": "session_device_gate", "tag": "cody-1", "host": host, "open": true,
                           "approvals": "open"], rig)
    }

    /// A card that is allowable on the rig's clock.
    private func deliverCard(_ rig: Rig, id: String, createdOffsetMs: UInt64 = 1_000) async throws {
        var card = try ApprovalCardFixtures.card("plain-bash")
        card["card_id"] = id
        card["stall_id"] = "stall-\(id)"
        card["created_at_ms"] = ActRig.serverTimeMs - createdOffsetMs
        card["deadline_at_ms"] = ActRig.serverTimeMs + 900_000
        card = try ApprovalCardFixtures.consistent(card)
        // The chat draws a card only beside its waiting stall, and only a waiting stall's card is current.
        try await deliverStall(rig, id: id, state: "waiting")
        try await deliver(["type": "session_approval_card", "tag": "cody-1", "host": host, "card": card], rig)
    }

    private func deliverStall(_ rig: Rig, id: String, state: String) async throws {
        try await deliver(["type": "session_approval_stall", "tag": "cody-1", "host": host,
                           "stall_id": "stall-\(id)", "tool": "Bash", "target": "ls", "state": state], rig)
    }

    private func model(_ rig: Rig, _ id: String) throws -> ApprovalCardModel {
        let card = try XCTUnwrap(rig.store.approvalCards.first { $0.cardId == id }, "card \(id) is in the store")
        return ApprovalCardModel(card: card, gate: rig.store.approvalsGate, host: host)
    }

    /// Taps Deny or Allow on the card and waits until the answer is out.
    private func answer(_ rig: Rig, _ id: String, _ choice: ApprovalChoice) async throws {
        XCTAssertEqual(rig.actions.answerApproval(card: try model(rig, id), answer: choice), .started)
        await actEventually("the answer to \(id) is sent") { rig.actions.approvalProgress[id] == .sent(choice) }
    }

    private func answerActionId(_ rig: Rig) throws -> String {
        let frame = try XCTUnwrap(rig.act.transport.sends("device_act_approve").last)
        let proof = try XCTUnwrap(frame["proof"] as? [String: Any])
        return try XCTUnwrap(proof["action_id"] as? String)
    }

    private func isKept(_ rig: Rig, _ id: String) -> Bool {
        rig.store.approvalCards.contains { $0.cardId == id }
            && rig.store.keptApprovalCard(forStall: "stall-\(id)")?.cardId == id
    }

    private func allowedResult(_ rig: Rig) throws -> HostedServerMsg {
        actResultFrame(try answerActionId(rig), .answered, host: host, by: "Ada's iPhone", choice: "allow_once")
    }

    // MARK: - (a) The stall ends while the answer is in flight

    func testTheCardIsKeptWhenItsStallEndsWhileThisPhonesAnswerIsInFlightAndWhenTheResultComes() async throws {
        let rig = await makeRig()
        try await deliverGateOpen(rig)
        try await deliverCard(rig, id: "a")
        try await answer(rig, "a", .allowOnce)

        try await deliverStall(rig, id: "a", state: "approved")

        XCTAssertEqual(rig.store.approvalCards.map(\.cardId), ["a"], "kept: this phone's answer is out")
        XCTAssertTrue(isKept(rig, "a"))
        XCTAssertNil(rig.store.currentApprovalCard, "a card whose stall ended is no longer the one to answer")

        rig.actions.handle(try allowedResult(rig))

        XCTAssertEqual(rig.actions.approvalProgress["a"], .answered(.allowOnce))
        XCTAssertTrue(isKept(rig, "a"), "still kept once the host accepted it")
        XCTAssertEqual(rig.actions.approvalStatusText(cardId: "a", denyOnly: nil), "Allowed from Ada's iPhone")
    }

    // MARK: - (b) The result comes first

    func testTheCardIsKeptWhenTheResultComesBeforeTheStallEnds() async throws {
        let rig = await makeRig()
        try await deliverGateOpen(rig)
        try await deliverCard(rig, id: "a")
        try await answer(rig, "a", .allowOnce)

        rig.actions.handle(try allowedResult(rig))
        XCTAssertEqual(rig.actions.approvalProgress["a"], .answered(.allowOnce))
        XCTAssertEqual(rig.store.approvalCards.map(\.cardId), ["a"], "the stall has not ended yet")

        try await deliverStall(rig, id: "a", state: "approved")

        XCTAssertTrue(isKept(rig, "a"))
        XCTAssertEqual(rig.actions.approvalStatusText(cardId: "a", denyOnly: nil), "Allowed from Ada's iPhone")
    }

    func testADenyThisPhoneSentIsKeptToo() async throws {
        let rig = await makeRig()
        try await deliverGateOpen(rig)
        try await deliverCard(rig, id: "a")
        try await answer(rig, "a", .deny)

        try await deliverStall(rig, id: "a", state: "denied")
        rig.actions.handle(actResultFrame(try answerActionId(rig), .answered, host: host, by: "Ada's iPhone", choice: "deny"))

        XCTAssertTrue(isKept(rig, "a"))
        XCTAssertEqual(rig.actions.approvalStatusText(cardId: "a", denyOnly: nil), "Denied from Ada's iPhone")
    }

    // MARK: - (c) No answer from this phone

    func testWithNoAnswerFromThisPhoneTheStallEndingRemovesTheCard() async throws {
        let rig = await makeRig()
        try await deliverGateOpen(rig)
        try await deliverCard(rig, id: "a")
        XCTAssertEqual(rig.store.approvalCards.map(\.cardId), ["a"])

        try await deliverStall(rig, id: "a", state: "approved")

        XCTAssertTrue(rig.store.approvalCards.isEmpty)
        XCTAssertNil(rig.store.keptApprovalCard(forStall: "stall-a"))
        XCTAssertNil(rig.store.currentApprovalCard)
    }

    func testACardAnsweredOnTheMacIsRemovedWhenItsStallEnds() async throws {
        let rig = await makeRig()
        try await deliverGateOpen(rig)
        try await deliverCard(rig, id: "a")

        try await deliverStall(rig, id: "a", state: "denied")

        XCTAssertTrue(rig.store.approvalCards.isEmpty)
    }

    // MARK: - (d) Someone else answered first

    func testAnAnswerSomeoneElseGaveFirstReleasesTheKeptCardOnceTheProgressChanges() async throws {
        let rig = await makeRig()
        try await deliverGateOpen(rig)
        try await deliverCard(rig, id: "a")
        try await answer(rig, "a", .allowOnce)
        try await deliverStall(rig, id: "a", state: "approved")
        XCTAssertTrue(isKept(rig, "a"), "kept while this phone's answer is in flight")

        rig.actions.handle(actResultFrame(try answerActionId(rig), .answeredElsewhere, host: host,
                                          by: "Second iPad", choice: "deny"))

        XCTAssertEqual(rig.actions.approvalProgress["a"], .answeredElsewhere(by: "Second iPad"))
        XCTAssertTrue(rig.store.approvalCards.isEmpty, "someone else's answer is not this phone's to keep")
        XCTAssertNil(rig.store.keptApprovalCard(forStall: "stall-a"))
    }

    func testAnAnswerSomeoneElseGaveFirstThatArrivesBeforeTheStallEndsLeavesNothingKept() async throws {
        let rig = await makeRig()
        try await deliverGateOpen(rig)
        try await deliverCard(rig, id: "a")
        try await answer(rig, "a", .allowOnce)
        rig.actions.handle(actResultFrame(try answerActionId(rig), .answeredElsewhere, host: host,
                                          by: "kobe", choice: "deny"))

        try await deliverStall(rig, id: "a", state: "denied")

        XCTAssertTrue(rig.store.approvalCards.isEmpty)
    }

    func testARefusedAnswerDoesNotKeepTheCardOnceItsStallEnds() async throws {
        let rig = await makeRig()
        try await deliverGateOpen(rig)
        try await deliverCard(rig, id: "a")
        try await answer(rig, "a", .allowOnce)
        try await deliverStall(rig, id: "a", state: "approved")
        XCTAssertTrue(isKept(rig, "a"))

        rig.actions.handle(actResultFrame(try answerActionId(rig), .refused, host: host, reason: .notPending))

        XCTAssertTrue(rig.store.approvalCards.isEmpty)
    }

    // MARK: - (e) A new card while an old one is kept

    func testANewWaitingCardIsTheCurrentOneWhileAnOldKeptCardRemains() async throws {
        let rig = await makeRig()
        try await deliverGateOpen(rig)
        try await deliverCard(rig, id: "old", createdOffsetMs: 2_000)
        try await answer(rig, "old", .allowOnce)
        try await deliverStall(rig, id: "old", state: "approved")
        XCTAssertTrue(isKept(rig, "old"))

        try await deliverCard(rig, id: "new", createdOffsetMs: 500)

        XCTAssertEqual(rig.store.currentApprovalCard?.cardId, "new")
        XCTAssertEqual(Set(rig.store.approvalCards.map(\.cardId)), ["old", "new"])
        XCTAssertTrue(isKept(rig, "old"), "the old one is still there, read-only, with its outcome")
        XCTAssertEqual(rig.store.keptApprovalCard(forStall: "stall-old")?.cardId, "old")
        XCTAssertNil(rig.store.keptApprovalCard(forStall: "stall-new"), "a waiting card is not a kept one")
    }

    func testAKeptCardIsNotReusedAsTheCurrentCardEvenWhenItIsTheOnlyOne() async throws {
        let rig = await makeRig()
        try await deliverGateOpen(rig)
        try await deliverCard(rig, id: "a")
        try await answer(rig, "a", .allowOnce)
        try await deliverStall(rig, id: "a", state: "approved")

        XCTAssertNil(rig.store.currentApprovalCard)
        XCTAssertEqual(rig.store.keptApprovalCard(forStall: "stall-a")?.cardId, "a")
    }

    // MARK: - What this phone says it keeps

    func testThisPhoneKeepsACardOnlyWhileItsAnswerIsInFlightOrAccepted() async throws {
        let rig = await makeRig()
        try await deliverGateOpen(rig)
        try await deliverCard(rig, id: "a")
        try await deliverCard(rig, id: "b", createdOffsetMs: 500)
        XCTAssertFalse(rig.actions.keepsCard(cardId: "a"), "no answer, nothing to keep")

        // Authenticating.
        rig.act.authenticator.mode = .suspend
        XCTAssertEqual(rig.actions.answerApproval(card: try model(rig, "a"), answer: .allowOnce), .started)
        await actEventually("Face ID is up") { rig.act.authenticator.pendingCount == 1 }
        XCTAssertEqual(rig.actions.approvalProgress["a"], .authenticating)
        XCTAssertTrue(rig.actions.keepsCard(cardId: "a"), "authenticating")

        // Sent.
        rig.act.authenticator.resumePending(with: SpyContext())
        await actEventually("the allow is sent") { rig.actions.approvalProgress["a"] == .sent(.allowOnce) }
        XCTAssertTrue(rig.actions.keepsCard(cardId: "a"), "sent")

        // Answered.
        rig.actions.handle(try allowedResult(rig))
        XCTAssertTrue(rig.actions.keepsCard(cardId: "a"), "answered")
        XCTAssertFalse(rig.actions.keepsCard(cardId: "b"), "another card is not kept")
        // a's stall ended, so b is now the current card.
        try await deliverStall(rig, id: "a", state: "approved")

        // Answered elsewhere, refused: not kept.
        rig.act.authenticator.mode = .succeed
        try await answer(rig, "b", .deny)
        XCTAssertTrue(rig.actions.keepsCard(cardId: "b"))
        rig.actions.handle(actResultFrame(try answerActionId(rig), .answeredElsewhere, host: host, by: "kobe", choice: "allow_once"))
        XCTAssertFalse(rig.actions.keepsCard(cardId: "b"), "answered elsewhere")
    }

    func testAnApprovalProgressChangeIsAnnouncedEachTimeItChanges() async throws {
        let rig = await makeRig()
        try await deliverGateOpen(rig)
        try await deliverCard(rig, id: "a")
        var announced = 0
        let store = rig.store
        rig.actions.onApprovalProgress = {
            announced += 1
            store.pruneEndedCards()
        }

        try await answer(rig, "a", .deny)
        let afterSent = announced
        XCTAssertGreaterThanOrEqual(afterSent, 1, "authenticating and sent are changes")

        rig.actions.handle(actResultFrame(try answerActionId(rig), .answered, host: host, by: "Ada's iPhone", choice: "deny"))

        XCTAssertGreaterThan(announced, afterSent, "the result is a change too")
    }
}
