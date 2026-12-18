// NostromoKit — HostedChatActionsDenyAllTests.swift
//
// "Deny" from an approval notification ends in ONE button on the Deny-only confirm (N1), and that button's
// verb is `HostedChatActions.denyAll(cards:)`. What these guard:
//   - every card the screen drew is denied, not just the current one, behind ONE authentication, which is ALWAYS
//     a fresh one (its own context, dropped afterwards), even while an Act session is open;
//   - nothing is signed or sent until that authentication passes;
//   - Face ID cancelled: nothing leaves the phone and no card is left "authenticating";
//   - a card whose stall ended (or is gone from the store, or timed out) while Face ID was up is not signed;
//   - sending unavailable (focus closed, host not accepting, chat not current): refused, nothing asked;
//   - an Allow is never signed: every approve that goes out says `deny`.

import XCTest
import LocalAuthentication
@testable import NostromoKit

@MainActor
final class HostedChatActionsDenyAllTests: XCTestCase {

    private let host = "kobe"

    private struct Setup {
        let rig: ActRig
        let actions: HostedChatActions
        let source: ApprovalSourceBox
        let first: ApprovalCardModel
        let second: ApprovalCardModel
        var both: [ApprovalCardModel] { [first, second] }
    }

    private func cardObject(id: String, edit: (inout [String: Any]) -> Void = { _ in }) throws -> [String: Any] {
        var card = try ApprovalCardFixtures.card("plain-bash")
        card["card_id"] = id
        card["stall_id"] = "stall-\(id)"
        card["created_at_ms"] = ActRig.serverTimeMs - 1_000
        card["deadline_at_ms"] = ActRig.serverTimeMs + 900_000
        edit(&card)
        return try ApprovalCardFixtures.consistent(card)
    }

    /// Two waiting cards in the store, `card-1` first (so the only "current" one), `card-2` behind it.
    private func makeSetup(hostsAccepted: [String]? = nil) async throws -> Setup {
        let rig = ActRig()
        rig.putAtAct(hostsAccepted: hostsAccepted ?? [host])
        let actions = await rig.makeActions(host: host, tag: "cody-1")
        actions.update(chatCurrent: true, gateOpen: true)
        let source = ApprovalSourceBox()
        let first = try ApprovalCardFixtures.model(try cardObject(id: "card-1"))
        let second = try ApprovalCardFixtures.model(try cardObject(id: "card-2"))
        source.show(first)
        source.show(second)
        source.install(on: actions)
        XCTAssertEqual(source.cards.first?.cardId, "card-1")
        return Setup(rig: rig, actions: actions, source: source, first: first, second: second)
    }

    private func approveFrames(_ setup: Setup) -> [[String: Any]] { setup.rig.transport.sends("device_act_approve") }

    private func sentCardIds(_ setup: Setup) -> Set<String> {
        Set(approveFrames(setup).compactMap { $0["card_id"] as? String })
    }

    private func assertNothingTransmitted(_ setup: Setup, _ what: String = "",
                                          file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(approveFrames(setup).isEmpty, "an approve was transmitted \(what)", file: file, line: line)
        XCTAssertTrue(setup.rig.transport.sentTypes.isEmpty,
                      "nothing at all goes out: \(setup.rig.transport.sentTypes) \(what)", file: file, line: line)
    }

    /// No Allow was ever signed: every approve that went out says deny.
    private func assertOnlyDeniesWereSent(_ setup: Setup, file: StaticString = #filePath, line: UInt = #line) {
        for frame in approveFrames(setup) {
            XCTAssertEqual(frame["answer"] as? String, "deny", "frame \(frame["card_id"] ?? "?")", file: file, line: line)
        }
    }

    /// Denies both cards with Face ID held open; returns once the prompt is up and nothing has been decided.
    private func denyBothWithFaceIDUp(_ setup: Setup) async {
        setup.rig.authenticator.mode = .suspend
        XCTAssertEqual(setup.actions.denyAll(cards: setup.both), .started)
        await actEventually("the authentication prompt is up") { setup.rig.authenticator.pendingCount == 1 }
    }

    private func passFaceID(_ setup: Setup) async {
        setup.rig.authenticator.resumePending(with: SpyContext())
        await actEventually("no card is authenticating any more") {
            setup.actions.approvalProgress["card-1"] != .authenticating
                && setup.actions.approvalProgress["card-2"] != .authenticating
        }
        await actSettle()
    }

    // MARK: - Every card, one authentication

    func testDenyingAllSignsAndSendsADenyForEachCardBehindOneAuthentication() async throws {
        let setup = try await makeSetup()

        XCTAssertEqual(setup.actions.denyAll(cards: setup.both), .started)
        await actEventually("both denies are sent") {
            setup.actions.approvalProgress["card-1"] == .sent(.deny)
                && setup.actions.approvalProgress["card-2"] == .sent(.deny)
        }
        await actSettle()

        XCTAssertEqual(setup.rig.authenticator.callCount, 1, "one Face ID / passcode prompt for the whole batch")
        let frames = approveFrames(setup)
        XCTAssertEqual(frames.count, 2)
        XCTAssertEqual(sentCardIds(setup), ["card-1", "card-2"], "the card that is not current is denied too")
        for model in setup.both {
            let frame = frames.first { $0["card_id"] as? String == model.card.cardId }
            XCTAssertEqual(frame?["answer"] as? String, "deny")
            XCTAssertEqual(frame?["card_digest"] as? String, model.localDigest, "what was drawn is what is signed")
            XCTAssertEqual(frame?["nonce"] as? String, model.card.nonce)
        }
        assertOnlyDeniesWereSent(setup)
    }

    func testNothingIsSignedOrSentUntilTheAuthenticationPasses() async throws {
        let setup = try await makeSetup()

        await denyBothWithFaceIDUp(setup)
        await actSettle()

        assertNothingTransmitted(setup, "(while the prompt is up)")
        XCTAssertEqual(setup.actions.approvalProgress["card-1"], .authenticating)
        XCTAssertEqual(setup.actions.approvalProgress["card-2"], .authenticating)

        await passFaceID(setup)

        XCTAssertEqual(sentCardIds(setup), ["card-1", "card-2"])
        XCTAssertEqual(setup.rig.authenticator.callCount, 1)
        assertOnlyDeniesWereSent(setup)
    }

    /// The opposite of "an open session signs on the button alone": a Deny from a notification ALWAYS asks, with
    /// a context of its own, even while an Act session is open.
    func testAnOpenActSessionStillAsksFaceIDAndSignsNothingUntilItPasses() async throws {
        let setup = try await makeSetup()
        await setup.rig.unlock()
        let promptsBefore = setup.rig.authenticator.callCount
        setup.rig.authenticator.mode = .suspend

        XCTAssertEqual(setup.actions.denyAll(cards: setup.both), .started)
        await actEventually("Face ID is asked again") { setup.rig.authenticator.pendingCount == 1 }
        await actSettle()

        XCTAssertEqual(setup.rig.authenticator.callCount, promptsBefore + 1, "the open session did not stand in")
        assertNothingTransmitted(setup, "(an open session, Face ID still up)")
        XCTAssertEqual(setup.actions.approvalProgress["card-1"], .authenticating)

        let context = SpyContext()
        setup.rig.authenticator.resumePending(with: context)
        await actEventually("both denies are sent") {
            setup.actions.approvalProgress["card-1"] == .sent(.deny)
                && setup.actions.approvalProgress["card-2"] == .sent(.deny)
        }
        XCTAssertEqual(setup.rig.authenticator.callCount, promptsBefore + 1, "one prompt for the whole batch")
        XCTAssertEqual(approveFrames(setup).count, 2)
        assertOnlyDeniesWereSent(setup)
        XCTAssertEqual(context.invalidateCount, 1, "the context of this one answer is dropped afterwards")
    }

    func testAnOpenActSessionCancelledAtFaceIDSendsNothing() async throws {
        let setup = try await makeSetup()
        await setup.rig.unlock()
        setup.rig.authenticator.mode = .fail

        XCTAssertEqual(setup.actions.denyAll(cards: setup.both), .started)
        await actEventually("the cancel clears both cards") {
            setup.actions.approvalProgress["card-1"] == nil && setup.actions.approvalProgress["card-2"] == nil
        }
        await actSettle()

        assertNothingTransmitted(setup, "(an open session, Face ID cancelled)")
    }

    func testTheFaceIDSheetOfADenyNamesTheHostAndHowManyRequests() async throws {
        let setup = try await makeSetup()
        setup.rig.authenticator.mode = .suspend
        _ = setup.actions.denyAll(cards: setup.both)
        await actEventually("prompt") { setup.rig.authenticator.pendingCount == 1 }
        XCTAssertEqual(setup.rig.authenticator.reasons.last, "Deny 2 requests on kobe")
        setup.rig.authenticator.resumePending(with: nil)
        await actSettle()
    }

    func testASecondDenyAllWhileTheFirstIsInFlightIsBusyAndAsksNothingMore() async throws {
        let setup = try await makeSetup()
        await denyBothWithFaceIDUp(setup)

        XCTAssertEqual(setup.actions.denyAll(cards: setup.both), .busy)
        await actSettle()

        XCTAssertEqual(setup.rig.authenticator.pendingCount, 1)
        XCTAssertEqual(setup.rig.authenticator.callCount, 1)
        await passFaceID(setup)
        XCTAssertEqual(approveFrames(setup).count, 2, "each card is denied once")
    }

    func testACardThatOnlyAllowsDenyIsDeniedLikeAnyOther() async throws {
        let setup = try await makeSetup()
        let denyOnly = try ApprovalCardFixtures.model(try cardObject(id: "card-2") { $0["deny_only"] = "secret" })
        setup.source.show(denyOnly)

        XCTAssertEqual(setup.actions.denyAll(cards: [setup.first, denyOnly]), .started)
        await actEventually("both denies are sent") {
            setup.actions.approvalProgress["card-1"] == .sent(.deny)
                && setup.actions.approvalProgress["card-2"] == .sent(.deny)
        }

        XCTAssertEqual(sentCardIds(setup), ["card-1", "card-2"])
        assertOnlyDeniesWereSent(setup)
    }

    // MARK: - Cancelled

    func testFaceIDCancelledSendsNothingAndLeavesNoCardAuthenticating() async throws {
        let setup = try await makeSetup()
        await denyBothWithFaceIDUp(setup)
        XCTAssertEqual(setup.actions.approvalProgress["card-1"], .authenticating)

        setup.rig.authenticator.resumePending(with: nil)   // the operator cancels
        await actEventually("the cards are no longer authenticating") {
            setup.actions.approvalProgress["card-1"] == nil && setup.actions.approvalProgress["card-2"] == nil
        }
        await actSettle()

        assertNothingTransmitted(setup, "(Face ID cancelled)")
        XCTAssertNil(setup.actions.approvalProgress["card-1"])
        XCTAssertNil(setup.actions.approvalProgress["card-2"])
        XCTAssertEqual(setup.rig.authenticator.pendingCount, 0)
    }

    func testAfterACancelTheOperatorCanDenyAgain() async throws {
        let setup = try await makeSetup()
        setup.rig.authenticator.mode = .fail
        XCTAssertEqual(setup.actions.denyAll(cards: setup.both), .started)
        await actEventually("the cancel clears both cards") {
            setup.actions.approvalProgress["card-1"] == nil && setup.actions.approvalProgress["card-2"] == nil
        }
        assertNothingTransmitted(setup)

        setup.rig.authenticator.mode = .succeed
        XCTAssertEqual(setup.actions.denyAll(cards: setup.both), .started)
        await actEventually("both denies are sent") {
            setup.actions.approvalProgress["card-1"] == .sent(.deny)
                && setup.actions.approvalProgress["card-2"] == .sent(.deny)
        }
        XCTAssertEqual(approveFrames(setup).count, 2)
        assertOnlyDeniesWereSent(setup)
    }

    // MARK: - A card that is no longer waiting

    func testACardWhoseStallEndedWhileFaceIDWasUpIsNotSignedAndTheOtherIs() async throws {
        let setup = try await makeSetup()
        await denyBothWithFaceIDUp(setup)

        setup.actions.approvalStallEnd = { id in id == "card-1" ? StallState.denied : nil }   // answered on the Mac
        await passFaceID(setup)

        XCTAssertEqual(sentCardIds(setup), ["card-2"], "only the card that still waits is signed")
        XCTAssertEqual(setup.actions.approvalProgress["card-1"], .refused(.notPending))
        XCTAssertEqual(setup.actions.approvalProgress["card-2"], .sent(.deny))
        assertOnlyDeniesWereSent(setup)
    }

    func testACardAnsweredElsewhereAsApprovedIsNotSignedEither() async throws {
        let setup = try await makeSetup()
        await denyBothWithFaceIDUp(setup)

        setup.actions.approvalStallEnd = { id in id == "card-2" ? StallState.approved : nil }
        await passFaceID(setup)

        XCTAssertEqual(sentCardIds(setup), ["card-1"])
        XCTAssertEqual(setup.actions.approvalProgress["card-2"], .answeredElsewhere(by: host))
        assertOnlyDeniesWereSent(setup)
    }

    func testACardGoneFromTheStoreWhileFaceIDWasUpIsNotSigned() async throws {
        let setup = try await makeSetup()
        await denyBothWithFaceIDUp(setup)

        setup.source.cards.removeAll { $0.cardId == "card-2" }
        await passFaceID(setup)

        XCTAssertEqual(sentCardIds(setup), ["card-1"])
        XCTAssertEqual(setup.actions.approvalProgress["card-2"], .refused(.notPending))
        assertOnlyDeniesWereSent(setup)
    }

    func testWhenEveryCardEndedWhileFaceIDWasUpNothingIsTransmitted() async throws {
        let setup = try await makeSetup()
        await denyBothWithFaceIDUp(setup)

        setup.source.cards = []
        await passFaceID(setup)

        assertNothingTransmitted(setup, "(every card ended)")
        XCTAssertEqual(setup.actions.approvalProgress["card-1"], .refused(.notPending))
        XCTAssertEqual(setup.actions.approvalProgress["card-2"], .refused(.notPending))
    }

    func testCardsThatTimedOutWhileFaceIDWasUpAreNotSigned() async throws {
        let setup = try await makeSetup()
        await denyBothWithFaceIDUp(setup)

        setup.rig.time.advance(seconds: 901)   // their 15 minutes run out while the prompt is up
        await passFaceID(setup)

        assertNothingTransmitted(setup, "(timed out)")
        XCTAssertEqual(setup.actions.approvalProgress["card-1"], .refused(.timedOut))
        XCTAssertEqual(setup.actions.approvalProgress["card-2"], .refused(.timedOut))
    }

    // MARK: - Unavailable

    func testDenyAllIsUnavailableWhenSendingIsNotOpenAndNothingIsAsked() async throws {
        let cases: [(String, (Setup) -> Void)] = [
            ("the focus gate is closed", { $0.actions.update(chatCurrent: true, gateOpen: false) }),
            ("the chat is not current", { $0.actions.update(chatCurrent: false, gateOpen: true) }),
        ]
        for (what, change) in cases {
            let setup = try await makeSetup()
            change(setup)
            XCTAssertNotEqual(setup.actions.canSend, .ok, what)

            XCTAssertEqual(setup.actions.denyAll(cards: setup.both), .unavailable, what)
            await actSettle()

            XCTAssertEqual(setup.rig.authenticator.callCount, 0, "no prompt: \(what)")
            assertNothingTransmitted(setup, "(\(what))")
            XCTAssertNil(setup.actions.approvalProgress["card-1"], what)
            XCTAssertNil(setup.actions.approvalProgress["card-2"], what)
        }
    }

    func testDenyAllIsUnavailableForAHostThisDeviceIsNotAcceptedBy() async throws {
        let setup = try await makeSetup(hostsAccepted: ["somewhere-else"])
        XCTAssertNotEqual(setup.actions.canSend, .ok)

        XCTAssertEqual(setup.actions.denyAll(cards: setup.both), .unavailable)
        await actSettle()

        XCTAssertEqual(setup.rig.authenticator.callCount, 0)
        assertNothingTransmitted(setup)
    }

    func testDenyAllIsUnavailableWithNoCardsOrOnlyCardsWhoseGateIsClosed() async throws {
        let setup = try await makeSetup()
        XCTAssertEqual(setup.actions.denyAll(cards: []), .unavailable)

        let closed = [try ApprovalCardFixtures.model(try cardObject(id: "card-1"), gate: .switchedOff),
                      try ApprovalCardFixtures.model(try cardObject(id: "card-2"), gate: .focusClosed)]
        XCTAssertEqual(setup.actions.denyAll(cards: closed), .unavailable)
        await actSettle()

        XCTAssertEqual(setup.rig.authenticator.callCount, 0)
        assertNothingTransmitted(setup)
    }
}
