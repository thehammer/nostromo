// NostromoKit — ApprovalRecheckStallEndedTests.swift
//
// "Allow is a deliberate act on a card that is still current", through the REAL store. A card whose
// Allow is waiting on Face ID is KEPT on screen by the store even when its stall ends meanwhile (this
// phone's answer is under way), so the store's card list alone cannot say it is no longer current.
// After Face ID the re-check therefore asks the stall itself. The store and the actions are wired
// exactly as `DaemonStore.openHostedChat` wires them. What these guard, each with NOTHING signed and
// NOTHING on the wire:
//   * the stall ended `approved` while Face ID was up: someone answered first ("Answered on kobe");
//   * the stall ended after the card's deadline: "Timed out on kobe";
//   * the stall ended before the deadline (withdrawn, e.g. re-held as a new stall): "This request is
//     no longer waiting", and a NEW card for a new stall does not make the old one signable;
//   * with no stall-end source wired, a card whose stall ended is still not signed (the cards the
//     store offers as current are only the waiting ones);
//   * the happy path through the same wiring signs exactly once.

import XCTest
@testable import NostromoKit

@MainActor
final class ApprovalRecheckStallEndedTests: XCTestCase {

    private struct Rig {
        let store: HostedChatStore
        let chatTransport: ChatFakeTransport
        let act: ActRig
        let actions: HostedChatActions
    }

    private let host = "kobe"
    private let cardId = "a"

    private func makeRig(wireStallEnd: Bool = true) async -> Rig {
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
        actions.approvalSource = { [weak store] in (store?.waitingApprovalCards ?? [], store?.approvalsGate ?? .unknown) }
        actions.approvalCurrentCardId = { [weak store] in
            store.flatMap { ApprovalSequence.currentCardId(stalls: $0.stalls, waitingCards: $0.waitingApprovalCards, gate: $0.approvalsGate) }
        }
        if wireStallEnd {
            actions.approvalStallEnd = { [weak store] in store?.stallEnd(forCard: $0) }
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

    /// Delivers the gate and card `a`, taps Allow, and leaves Face ID up.
    private func tapAllowWithFaceIDUp(_ rig: Rig) async throws {
        try await deliverGateOpen(rig)
        try await deliverCard(rig, id: cardId)
        rig.act.authenticator.mode = .suspend
        XCTAssertEqual(rig.actions.answerApproval(card: try model(rig, cardId), answer: .allowOnce), .started)
        await actEventually("the Face ID prompt is up") { rig.act.authenticator.pendingCount == 1 }
        XCTAssertEqual(rig.actions.approvalProgress[cardId], .authenticating)
    }

    private func passFaceID(_ rig: Rig) async {
        rig.act.authenticator.resumePending(with: SpyContext())
        await actEventually("the answer is no longer authenticating") {
            rig.actions.approvalProgress[self.cardId] != .authenticating
        }
        await actSettle()
    }

    private func assertNothingTransmitted(_ rig: Rig, _ what: String,
                                          file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(rig.act.transport.sends("device_act_approve").isEmpty,
                      "an approve was transmitted \(what)", file: file, line: line)
        XCTAssertTrue(rig.act.transport.sentTypes.isEmpty,
                      "nothing at all goes out: \(rig.act.transport.sentTypes) \(what)", file: file, line: line)
    }

    // MARK: - Still waiting

    func testAStillWaitingCardIsSignedAndSentExactlyOnceThroughTheRealWiring() async throws {
        let rig = await makeRig()
        try await tapAllowWithFaceIDUp(rig)

        await passFaceID(rig)

        XCTAssertEqual(rig.actions.approvalProgress[cardId], .sent(.allowOnce))
        let frames = rig.act.transport.sends("device_act_approve")
        XCTAssertEqual(frames.count, 1)
        XCTAssertEqual(frames.first?["card_id"] as? String, cardId)
        XCTAssertEqual(frames.first?["answer"] as? String, "allow_once")
    }

    // MARK: - The stall ended while Face ID was up

    func testAStallThatWasApprovedElsewhereDuringFaceIDIsNotSignedAndSaysAnsweredOnTheHost() async throws {
        let rig = await makeRig()
        try await tapAllowWithFaceIDUp(rig)

        try await deliverStall(rig, id: cardId, state: "approved")
        XCTAssertTrue(rig.store.approvalCards.contains { $0.cardId == cardId }, "the card is kept while this phone's answer is under way")
        await passFaceID(rig)

        assertNothingTransmitted(rig, "(approved elsewhere)")
        XCTAssertEqual(rig.actions.approvalProgress[cardId], .answeredElsewhere(by: host))
        XCTAssertEqual(rig.actions.approvalStatusText(cardId: cardId, denyOnly: nil), "Answered on kobe")
        XCTAssertEqual(rig.actions.approvalStatusText(cardId: cardId, denyOnly: nil), ActCopy.answeredOn(host))
    }

    func testAStallThatEndedAfterTheCardsDeadlineIsNotSignedAndSaysItTimedOut() async throws {
        let rig = await makeRig()
        try await tapAllowWithFaceIDUp(rig)

        rig.act.time.advance(seconds: 901)   // the card's 15 minutes run out while the prompt is up
        try await deliverStall(rig, id: cardId, state: "denied")
        await passFaceID(rig)

        assertNothingTransmitted(rig, "(timed out)")
        XCTAssertEqual(rig.actions.approvalProgress[cardId], .refused(.timedOut))
        XCTAssertEqual(rig.actions.approvalStatusText(cardId: cardId, denyOnly: nil), ActCopy.timedOut(host: host))
    }

    func testAStallWithdrawnBeforeTheDeadlineIsNotSignedAndSaysItIsNoLongerWaitingEvenWhenANewCardCameForANewStall() async throws {
        let rig = await makeRig()
        try await tapAllowWithFaceIDUp(rig)

        try await deliverStall(rig, id: cardId, state: "denied")      // withdrawn by a re-hold
        try await deliverCard(rig, id: "b", createdOffsetMs: 500)     // the re-hold's new stall and card
        XCTAssertEqual(rig.store.currentApprovalCard?.cardId, "b")
        await passFaceID(rig)

        assertNothingTransmitted(rig, "(withdrawn)")
        XCTAssertEqual(rig.actions.approvalProgress[cardId], .refused(.notPending))
        XCTAssertEqual(rig.actions.approvalStatusText(cardId: cardId, denyOnly: nil), "This request is no longer waiting")
        XCTAssertEqual(rig.actions.approvalStatusText(cardId: cardId, denyOnly: nil), ActCopy.approvalNotPending)
        XCTAssertNil(rig.actions.approvalProgress["b"], "the new card is untouched")
    }

    func testAnEndedStallIsNotSignedEvenWhenNothingReportsHowItEnded() async throws {
        let rig = await makeRig(wireStallEnd: false)
        try await tapAllowWithFaceIDUp(rig)

        try await deliverStall(rig, id: cardId, state: "approved")
        XCTAssertTrue(rig.store.approvalCards.contains { $0.cardId == cardId }, "kept on screen, but no longer current")
        await passFaceID(rig)

        assertNothingTransmitted(rig, "(the kept card was offered as current)")
        XCTAssertEqual(rig.actions.approvalProgress[cardId], .refused(.notPending))
    }
}
