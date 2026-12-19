// NostromoKit — ApprovalRecheckAfterFaceIDTests.swift
//
// "Allow is a deliberate act on a card that is still current." Face ID takes seconds; in that time
// the card the person tapped can be withdrawn, replaced, closed or expire. After Face ID returns and
// BEFORE anything is signed, `HostedChatActions` asks the store (`approvalSource`) for its CURRENT
// cards and gate. What these guard:
//   * the happy path still signs and sends exactly one Allow;
//   * a card that is gone, a card with another digest or nonce, a card that is now Deny-only, a
//     closed gate, and a card past its deadline each sign and send NOTHING, and the card says why in
//     the phone's plain words;
//   * with no source wired at all nothing is signed;
//   * Deny never re-checks anything.
// The "nothing was transmitted" assertion is the one that fails if the re-check is removed.

import XCTest
import LocalAuthentication
@testable import NostromoKit

/// What the store currently holds, by hand: cards and the approvals gate. `install` wires it as the
/// `approvalSource` of a `HostedChatActions`, the way `DaemonStore.openHostedChat` wires the store.
@MainActor
final class ApprovalSourceBox {
    var cards: [ApprovalCardWire] = []
    var gate: ApprovalsGate = .open

    func install(on actions: HostedChatActions) {
        actions.approvalSource = { [self] in (cards, gate) }
        // The box's cards are the waiting ones, oldest first; the first is the current card.
        actions.approvalCurrentCardId = { [self] in gate == .open ? cards.first?.cardId : nil }
    }

    /// The store now holds exactly this card under its id (a new card with that id replaces the old).
    func show(_ model: ApprovalCardModel) { show(model.card) }

    func show(_ card: ApprovalCardWire) {
        cards.removeAll { $0.cardId == card.cardId }
        cards.append(card)
    }
}

@MainActor
final class ApprovalRecheckAfterFaceIDTests: XCTestCase {

    private let host = "kobe"
    private let cardId = "card-1"

    private struct Setup {
        let rig: ActRig
        let actions: HostedChatActions
        let source: ApprovalSourceBox
        let card: ApprovalCardModel
    }

    private func cardObject(id: String = "card-1", edit: (inout [String: Any]) -> Void = { _ in }) throws -> [String: Any] {
        var card = try ApprovalCardFixtures.card("plain-bash")
        card["card_id"] = id
        card["stall_id"] = "stall-\(id)"
        card["created_at_ms"] = ActRig.serverTimeMs - 1_000
        card["deadline_at_ms"] = ActRig.serverTimeMs + 900_000
        edit(&card)
        return try ApprovalCardFixtures.consistent(card)
    }

    private func makeSetup(wireSource: Bool = true) async throws -> Setup {
        let rig = ActRig()
        rig.putAtAct(hostsAccepted: [host])
        let actions = await rig.makeActions(host: host, tag: "cody-1")
        actions.update(chatCurrent: true, gateOpen: true)
        let source = ApprovalSourceBox()
        let card = try ApprovalCardFixtures.model(try cardObject())
        source.show(card)
        if wireSource { source.install(on: actions) }
        return Setup(rig: rig, actions: actions, source: source, card: card)
    }

    /// Taps Allow and leaves the Face ID prompt up.
    private func tapAllowWithFaceIDUp(_ setup: Setup) async {
        setup.rig.authenticator.mode = .suspend
        XCTAssertEqual(setup.actions.answerApproval(card: setup.card, answer: .allowOnce), .started)
        await actEventually("the Face ID prompt is up") { setup.rig.authenticator.pendingCount == 1 }
        XCTAssertEqual(setup.actions.approvalProgress[cardId], .authenticating)
    }

    /// The person passes Face ID, and the answer finishes one way or the other.
    private func passFaceID(_ setup: Setup) async {
        setup.rig.authenticator.resumePending(with: SpyContext())
        await actEventually("the answer is no longer authenticating") {
            setup.actions.approvalProgress[self.cardId] != .authenticating
        }
        await actSettle()
    }

    private func approveFrames(_ setup: Setup) -> [[String: Any]] { setup.rig.transport.sends("device_act_approve") }

    /// Nothing was signed into a frame and nothing went on the wire.
    private func assertNothingTransmitted(_ setup: Setup, _ what: String = "",
                                          file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(approveFrames(setup).isEmpty, "an approve was transmitted \(what)", file: file, line: line)
        XCTAssertTrue(setup.rig.transport.sentTypes.isEmpty,
                      "nothing at all goes out: \(setup.rig.transport.sentTypes) \(what)", file: file, line: line)
    }

    // MARK: - Screen left

    func testLeavingTheScreenWhileFaceIDIsUpSignsAndSendsNothing() async throws {
        let setup = try await makeSetup()
        await tapAllowWithFaceIDUp(setup)
        setup.actions.setScreenShown(false, token: setup.rig.rigScreenToken)

        await passFaceID(setup)

        assertNothingTransmitted(setup, "after the screen was left during Face ID")
        XCTAssertEqual(setup.actions.approvalProgress[cardId], .refused(.screenLeft))
    }

    /// Allow is refused at the tap, with no Face ID asked and nothing sent or shown.
    private func assertAllowRefusedAtTheTap(_ setup: Setup, _ what: String,
                                            file: StaticString = #filePath, line: UInt = #line) async {
        XCTAssertEqual(setup.actions.answerApproval(card: setup.card, answer: .allowOnce), .unavailable,
                       "Allow \(what)", file: file, line: line)
        await actSettle()
        XCTAssertEqual(setup.rig.authenticator.callCount, 0, "Face ID was asked \(what)", file: file, line: line)
        XCTAssertNil(setup.actions.approvalProgress[cardId], "nothing is shown on the card \(what)", file: file, line: line)
        assertNothingTransmitted(setup, what, file: file, line: line)
    }

    func testAnActionsBoxNobodyMarkedShownRefusesAllowAtTheTapWithoutAskingForFaceID() async throws {
        let setup = try await makeSetup()
        setup.actions.setScreenShown(false, token: setup.rig.rigScreenToken)
        XCTAssertFalse(setup.actions.screenShown)
        await assertAllowRefusedAtTheTap(setup, "when the only screen says it is not shown")
    }

    func testWithNoScreenRegisteredAtAllAllowIsRefusedAtTheTapWithoutAskingForFaceID() async throws {
        let setup = try await makeSetup()
        setup.actions.removeScreen(token: setup.rig.rigScreenToken)
        XCTAssertFalse(setup.actions.screenShown, "nothing registered fails closed")
        await assertAllowRefusedAtTheTap(setup, "when no screen is registered")
    }

    func testABrandNewActionsBoxWithNoScreenRegisteredRefusesAllowAtTheTap() async throws {
        let rig = ActRig()
        rig.putAtAct(hostsAccepted: [host])
        let actions = HostedChatActions(host: host, tag: "cody-1", transport: rig.transport, client: rig.client,
                                        store: rig.store, session: rig.session, clock: rig.clock, drafts: nil)
        await actPump()
        actions.update(chatCurrent: true, gateOpen: true)
        let source = ApprovalSourceBox()
        let card = try ApprovalCardFixtures.model(try cardObject())
        source.show(card)
        source.install(on: actions)
        XCTAssertFalse(actions.screenShown, "fail closed: false until a view says otherwise")

        await assertAllowRefusedAtTheTap(Setup(rig: rig, actions: actions, source: source, card: card),
                                         "on a box no view ever registered with")
    }

    func testDenyWithNoScreenShownIsUnchangedAndStillSends() async throws {
        for hide in ["not shown", "removed"] {
            let setup = try await makeSetup()
            if hide == "removed" {
                setup.actions.removeScreen(token: setup.rig.rigScreenToken)
            } else {
                setup.actions.setScreenShown(false, token: setup.rig.rigScreenToken)
            }

            XCTAssertEqual(setup.actions.answerApproval(card: setup.card, answer: .deny), .started, hide)
            await actEventually("the deny is sent (\(hide))") { setup.actions.approvalProgress[self.cardId] == .sent(.deny) }
            XCTAssertEqual(approveFrames(setup).count, 1, hide)
            XCTAssertEqual(approveFrames(setup).first?["answer"] as? String, "deny", hide)
        }
    }

    func testTheScreenStayingShownStillSigns() async throws {
        let setup = try await makeSetup()
        await tapAllowWithFaceIDUp(setup)
        XCTAssertTrue(setup.actions.screenShown)
        await passFaceID(setup)
        XCTAssertEqual(approveFrames(setup).count, 1)
    }

    func testLeavingAndComingBackWhileFaceIDIsUpStillSignsAndSendsNothing() async throws {
        let setup = try await makeSetup()
        await tapAllowWithFaceIDUp(setup)
        setup.actions.setScreenShown(false, token: setup.rig.rigScreenToken)
        setup.actions.setScreenShown(true, token: setup.rig.rigScreenToken)
        XCTAssertTrue(setup.actions.screenShown, "the screen is back by the time Face ID returns")

        await passFaceID(setup)

        assertNothingTransmitted(setup, "after the screen was left and came back during Face ID")
        XCTAssertEqual(setup.actions.approvalProgress[cardId], .refused(.screenLeft))
    }

    func testAViewReplacedByANewOneWhileFaceIDIsUpSignsAndSendsNothing() async throws {
        let setup = try await makeSetup()
        await tapAllowWithFaceIDUp(setup)
        setup.actions.removeScreen(token: setup.rig.rigScreenToken)
        setup.actions.setScreenShown(true, token: UUID())
        XCTAssertTrue(setup.actions.screenShown, "a new view shows the cards by the time Face ID returns")

        await passFaceID(setup)

        assertNothingTransmitted(setup, "after the view was replaced during Face ID")
        XCTAssertEqual(setup.actions.approvalProgress[cardId], .refused(.screenLeft))
    }

    func testOneOfTwoViewsGoingAwayBeforeTheTapStillLetsAllowSignOnce() async throws {
        for how in ["hidden", "removed"] {
            let setup = try await makeSetup()
            let other = UUID()
            setup.actions.setScreenShown(true, token: other)
            if how == "hidden" {
                setup.actions.setScreenShown(false, token: other)
            } else {
                setup.actions.removeScreen(token: other)
            }
            XCTAssertTrue(setup.actions.screenShown, how)

            await tapAllowWithFaceIDUp(setup)
            await passFaceID(setup)

            XCTAssertEqual(setup.actions.approvalProgress[cardId], .sent(.allowOnce), how)
            XCTAssertEqual(approveFrames(setup).count, 1, how)
        }
    }

    func testAStaleRemoveOfAnOldViewDoesNotHideTheNewOne() async throws {
        let setup = try await makeSetup()
        let newView = UUID()
        setup.actions.setScreenShown(true, token: newView)
        setup.actions.removeScreen(token: setup.rig.rigScreenToken)   // the old view's late disappear
        XCTAssertTrue(setup.actions.screenShown, "the new view still shows the cards")

        await tapAllowWithFaceIDUp(setup)
        await passFaceID(setup)

        XCTAssertEqual(setup.actions.approvalProgress[cardId], .sent(.allowOnce))
        XCTAssertEqual(approveFrames(setup).count, 1)
    }

    func testRemovingOrHidingATokenThatWasNeverShownIsHarmlessEvenDuringFaceID() async throws {
        let setup = try await makeSetup()
        setup.actions.removeScreen(token: UUID())
        let neverShown = UUID()
        setup.actions.setScreenShown(false, token: neverShown)
        XCTAssertTrue(setup.actions.screenShown)

        await tapAllowWithFaceIDUp(setup)
        setup.actions.removeScreen(token: UUID())
        setup.actions.removeScreen(token: neverShown)
        setup.actions.setScreenShown(false, token: UUID())
        await passFaceID(setup)

        XCTAssertEqual(setup.actions.approvalProgress[cardId], .sent(.allowOnce))
        XCTAssertEqual(approveFrames(setup).count, 1)
    }

    func testLeavingTheScreenHasItsOwnReasonAndPlainWordsDistinctFromARequestThatChanged() async throws {
        XCTAssertNotEqual(ActRefusalReason.screenLeft, .requestChanged)

        let setup = try await makeSetup()
        await tapAllowWithFaceIDUp(setup)
        setup.actions.setScreenShown(false, token: setup.rig.rigScreenToken)
        await passFaceID(setup)

        let shown = try XCTUnwrap(setup.actions.approvalStatusText(cardId: cardId, denyOnly: nil))
        XCTAssertEqual(shown, ActCopy.approvalScreenLeft)
        XCTAssertNotEqual(shown, ActCopy.approvalChanged, "leaving the screen does not say the request changed")
        let words = ActCopy.approvalRefusal(.screenLeft, host: host, device: "Ada's iPhone", denyOnly: nil)
        XCTAssertEqual(words, shown)
        XCTAssertFalse(words.trimmingCharacters(in: .whitespaces).isEmpty)
        XCTAssertFalse(words.contains("_"), "no raw code reaches the screen: \(words)")
        XCTAssertFalse(words.contains(ActRefusalReason.screenLeft.rawValue), words)
        for jargon in ["token", "error", "refused", "nonce", "digest", "screenLeft"] {
            XCTAssertFalse(words.localizedCaseInsensitiveContains(jargon), "no '\(jargon)' in: \(words)")
        }
        XCTAssertNil(words.rangeOfCharacter(from: .decimalDigits), "no codes or numbers: \(words)")
    }

    // MARK: - Still current

    func testWhenTheCardIsStillCurrentAfterFaceIDAllowIsSignedAndSentExactlyOnce() async throws {
        let setup = try await makeSetup()
        await tapAllowWithFaceIDUp(setup)

        await passFaceID(setup)

        XCTAssertEqual(setup.actions.approvalProgress[cardId], .sent(.allowOnce))
        let frames = approveFrames(setup)
        XCTAssertEqual(frames.count, 1)
        XCTAssertEqual(frames.first?["card_id"] as? String, cardId)
        XCTAssertEqual(frames.first?["card_digest"] as? String, setup.card.localDigest)
        XCTAssertEqual(frames.first?["nonce"] as? String, setup.card.card.nonce)
        XCTAssertEqual(frames.first?["answer"] as? String, "allow_once")
    }

    func testTheCardCanHaveOtherCardsBesideItAndStillBeAllowed() async throws {
        let setup = try await makeSetup()
        setup.source.show(try ApprovalCardFixtures.wire(try cardObject(id: "card-0")))
        setup.source.show(try ApprovalCardFixtures.wire(try cardObject(id: "card-2")))
        await tapAllowWithFaceIDUp(setup)

        await passFaceID(setup)

        XCTAssertEqual(approveFrames(setup).count, 1)
        XCTAssertEqual(setup.actions.approvalProgress[cardId], .sent(.allowOnce))
    }

    // MARK: - Gone, changed, closed, late

    func testACardWithdrawnDuringFaceIDIsNotSignedAndSaysItIsNoLongerWaiting() async throws {
        let setup = try await makeSetup()
        await tapAllowWithFaceIDUp(setup)

        setup.source.cards = []            // the stall ended while Face ID was up
        await passFaceID(setup)

        assertNothingTransmitted(setup)
        XCTAssertEqual(setup.actions.approvalProgress[cardId], .refused(.notPending))
        XCTAssertEqual(setup.actions.approvalStatusText(cardId: cardId, denyOnly: nil), ActCopy.approvalNotPending)
        XCTAssertEqual(ActCopy.approvalNotPending, "This request is no longer waiting")
    }

    func testACardReplacedByADifferentOneDuringFaceIDIsNotSignedAndSaysItChanged() async throws {
        let setup = try await makeSetup()
        await tapAllowWithFaceIDUp(setup)

        // Same card id, a different command (so another digest) and another nonce.
        let replacement = try cardObject {
            $0["nonce"] = "AAECAwQFBgcICQoLDA0ODx"
            $0["display"] = ApprovalFixtures.display(lines: ApprovalFixtures.plainBashLines("rm -rf /tmp/other"))
        }
        let wire = try ApprovalCardFixtures.wire(replacement)
        XCTAssertNotEqual(wire.cardDigest, setup.card.card.cardDigest)
        XCTAssertNotEqual(wire.nonce, setup.card.card.nonce)
        setup.source.show(wire)
        await passFaceID(setup)

        assertNothingTransmitted(setup)
        XCTAssertEqual(setup.actions.approvalProgress[cardId], .refused(.requestChanged))
        XCTAssertEqual(setup.actions.approvalStatusText(cardId: cardId, denyOnly: nil), ActCopy.approvalChanged)
        XCTAssertEqual(ActCopy.approvalChanged, "This request changed: look again")
    }

    func testAReplacementWithOnlyANewDigestOrOnlyANewNonceIsNotSignedEither() async throws {
        for what in ["digest", "nonce"] {
            let setup = try await makeSetup()
            await tapAllowWithFaceIDUp(setup)
            var replacement: [String: Any]
            if what == "digest" {
                replacement = try cardObject {
                    $0["display"] = ApprovalFixtures.display(lines: ApprovalFixtures.plainBashLines("ls -la /tmp"))
                }
            } else {
                replacement = try cardObject { $0["nonce"] = "AAECAwQFBgcICQoLDA0ODx" }
                replacement["card_digest"] = setup.card.card.cardDigest   // the claimed digest is the old one
            }
            let wire = try ApprovalCardFixtures.wire(replacement)
            if what == "digest" { XCTAssertEqual(wire.nonce, setup.card.card.nonce) }
            if what == "nonce" { XCTAssertEqual(wire.cardDigest, setup.card.card.cardDigest) }
            setup.source.show(wire)

            await passFaceID(setup)

            assertNothingTransmitted(setup, "(only the \(what) changed)")
            XCTAssertEqual(setup.actions.approvalProgress[cardId], .refused(.requestChanged), what)
        }
    }

    func testACardThatBecameDenyOnlyDuringFaceIDIsNotSigned() async throws {
        let setup = try await makeSetup()
        await tapAllowWithFaceIDUp(setup)

        setup.source.show(try ApprovalCardFixtures.wire(try cardObject { $0["deny_only"] = "secret" }))
        await passFaceID(setup)

        assertNothingTransmitted(setup)
        XCTAssertEqual(setup.actions.approvalProgress[cardId], .refused(.requestChanged))
        XCTAssertEqual(setup.actions.approvalStatusText(cardId: cardId, denyOnly: .secret), ActCopy.approvalChanged)
    }

    func testAnApprovalsGateThatClosedDuringFaceIDIsNotSignedAndSaysWhyInItsOwnWords() async throws {
        var wordings: [String: String] = [:]
        let cases: [(ApprovalsGate, ActRefusalReason, (Setup) -> String)] = [
            (.switchedOff, .approvalsOff, { _ in ActCopy.approvalsOff(host: self.host) }),
            (.unknown, .approvalsOff, { _ in ActCopy.approvalsOff(host: self.host) }),
            (.focusClosed, .focusClosed, { _ in ActCopy.keptOnHost(self.host) }),
            // The rig's phone is named "Ada's iPhone" (ActRig's default device name).
            (.notAccepted, .notAccepted, { _ in ActCopy.notAccepted(host: self.host, device: "Ada's iPhone") }),
        ]
        for (gate, reason, words) in cases {
            let setup = try await makeSetup()
            await tapAllowWithFaceIDUp(setup)

            setup.source.gate = gate
            await passFaceID(setup)

            assertNothingTransmitted(setup, "(gate \(gate))")
            XCTAssertEqual(setup.actions.approvalProgress[cardId], .refused(reason), "\(gate)")
            let text = try XCTUnwrap(setup.actions.approvalStatusText(cardId: cardId, denyOnly: nil), "\(gate)")
            XCTAssertEqual(text, words(setup), "\(gate)")
            wordings["\(gate)"] = text
        }

        XCTAssertEqual(ActCopy.approvalsOff(host: host), "Approvals from devices are off on kobe")
        XCTAssertEqual(wordings["switchedOff"], wordings["unknown"], "off and unknown say the same")
        let distinct = Set([wordings["switchedOff"], wordings["focusClosed"], wordings["notAccepted"]].compactMap { $0 })
        XCTAssertEqual(distinct.count, 3, "approvals off, focus closed and not accepted each have their own wording: \(wordings)")
    }

    func testTheFocusGateClosingDuringFaceIDIsNotSignedAndSaysApprovalsAreOff() async throws {
        let setup = try await makeSetup()
        await tapAllowWithFaceIDUp(setup)

        setup.actions.update(chatCurrent: true, gateOpen: false)
        await passFaceID(setup)

        assertNothingTransmitted(setup)
        XCTAssertEqual(setup.actions.approvalProgress[cardId], .refused(.approvalsOff))
        XCTAssertEqual(setup.actions.approvalStatusText(cardId: cardId, denyOnly: nil), ActCopy.approvalsOff(host: host))
    }

    func testACardThatExpiredDuringFaceIDIsNotSignedAndSaysItTimedOut() async throws {
        let setup = try await makeSetup()
        await tapAllowWithFaceIDUp(setup)
        XCTAssertFalse(setup.card.isExpired(atMs: setup.rig.clock.createdAtMs()))

        setup.rig.time.advance(seconds: 901)   // the card's 15 minutes run out while the prompt is up
        XCTAssertTrue(setup.card.isExpired(atMs: setup.rig.clock.createdAtMs()))
        await passFaceID(setup)

        assertNothingTransmitted(setup)
        XCTAssertEqual(setup.actions.approvalProgress[cardId], .refused(.timedOut))
        XCTAssertEqual(setup.actions.approvalStatusText(cardId: cardId, denyOnly: nil), ActCopy.timedOut(host: host))
    }

    // MARK: - The guard that makes all of the above true

    /// The mutation "Allow does not re-check after Face ID" passes the happy path and fails THIS test:
    /// for every way the card can stop being current while Face ID is up, not one approve is
    /// transmitted, not one frame of any kind is sent.
    func testWithoutAFreshCheckAStaleCardWouldHaveBeenSigned_soNoStaleCardIsEverTransmitted() async throws {
        let scenarios: [(String, (Setup) throws -> Void)] = [
            ("withdrawn", { $0.source.cards = [] }),
            ("replaced: new digest and nonce", {
                $0.source.show(try ApprovalCardFixtures.wire(try self.cardObject {
                    $0["nonce"] = "AAECAwQFBgcICQoLDA0ODx"
                    $0["display"] = ApprovalFixtures.display(lines: ApprovalFixtures.plainBashLines("echo other"))
                }))
            }),
            ("replaced: new nonce only", {
                var card = try self.cardObject { $0["nonce"] = "AAECAwQFBgcICQoLDA0ODx" }
                card["card_digest"] = $0.card.card.cardDigest
                $0.source.show(try ApprovalCardFixtures.wire(card))
            }),
            ("now deny-only", {
                $0.source.show(try ApprovalCardFixtures.wire(try self.cardObject { $0["deny_only"] = "remote_command" }))
            }),
            ("approvals switched off", { $0.source.gate = .switchedOff }),
            ("approvals gate unknown", { $0.source.gate = .unknown }),
            ("focus gate closed", { $0.actions.update(chatCurrent: true, gateOpen: false) }),
            ("expired", { $0.rig.time.advance(seconds: 901) }),
        ]

        for (what, change) in scenarios {
            let setup = try await makeSetup()
            await tapAllowWithFaceIDUp(setup)

            try change(setup)
            await passFaceID(setup)

            assertNothingTransmitted(setup, "(\(what))")
            XCTAssertNotEqual(setup.actions.approvalProgress[cardId], .sent(.allowOnce), what)
        }
    }

    func testWithNoSourceOfCurrentCardsAllowIsRefusedAtTheTapAndNothingIsAsked() async throws {
        let setup = try await makeSetup(wireSource: false)

        XCTAssertEqual(setup.actions.answerApproval(card: setup.card, answer: .allowOnce), .unavailable)
        await actSettle()

        XCTAssertEqual(setup.rig.authenticator.pendingCount, 0, "no Face ID prompt for a card that is not answerable")
        XCTAssertNil(setup.actions.approvalProgress[cardId])
        assertNothingTransmitted(setup)
    }

    // MARK: - Only the current card is answerable

    /// card-0 is older than card-1, so card-0 is the current card and card-1 is "Next".
    private func makeSetupWithAnOlderCardAhead() async throws -> Setup {
        let setup = try await makeSetup()
        setup.source.cards.insert(try ApprovalCardFixtures.wire(try cardObject(id: "card-0")), at: 0)
        return setup
    }

    func testAllowOnACardThatIsNotTheCurrentOneIsRefusedBeforeFaceID() async throws {
        let setup = try await makeSetupWithAnOlderCardAhead()

        XCTAssertEqual(setup.actions.answerApproval(card: setup.card, answer: .allowOnce), .unavailable)
        await actSettle()

        XCTAssertEqual(setup.rig.authenticator.pendingCount, 0)
        XCTAssertNil(setup.actions.approvalProgress[cardId], "nothing alarming is shown")
        assertNothingTransmitted(setup)
    }

    func testDenyOnACardThatIsNotTheCurrentOneIsRefusedAndNothingIsSent() async throws {
        let setup = try await makeSetupWithAnOlderCardAhead()

        XCTAssertEqual(setup.actions.answerApproval(card: setup.card, answer: .deny), .unavailable)
        await actSettle()

        XCTAssertNil(setup.actions.approvalProgress[cardId])
        assertNothingTransmitted(setup)
    }

    func testAnUnknownCardIdIsRefusedForBothAnswers() async throws {
        let setup = try await makeSetup()
        let stranger = try ApprovalCardFixtures.model(try cardObject(id: "card-9"))

        XCTAssertEqual(setup.actions.answerApproval(card: stranger, answer: .allowOnce), .unavailable)
        XCTAssertEqual(setup.actions.answerApproval(card: stranger, answer: .deny), .unavailable)
        await actSettle()

        assertNothingTransmitted(setup)
    }

    func testTheCurrentCardIsAnswerableByDeny() async throws {
        let setup = try await makeSetup()

        XCTAssertEqual(setup.actions.answerApproval(card: setup.card, answer: .deny), .started)
        await actEventually("the deny is sent") { setup.actions.approvalProgress[self.cardId] == .sent(.deny) }

        XCTAssertEqual(approveFrames(setup).count, 1)
        XCTAssertEqual(approveFrames(setup).first?["answer"] as? String, "deny")
    }

    // The rule after Face ID: the tapped card was the current one at the tap. If an OLDER card arrives
    // during Face ID it takes over as current, but the tapped card was read and is still a waiting,
    // unchanged request, so signing it stays correct (PR #673).
    func testAnOlderCardArrivingDuringFaceIDStillLetsTheTappedUnchangedCardBeSigned() async throws {
        let setup = try await makeSetup()
        await tapAllowWithFaceIDUp(setup)
        setup.source.cards.insert(try ApprovalCardFixtures.wire(try cardObject(id: "card-0")), at: 0)

        await passFaceID(setup)

        XCTAssertEqual(setup.actions.approvalProgress[cardId], .sent(.allowOnce))
        XCTAssertEqual(approveFrames(setup).first?["card_id"] as? String, cardId, "the TAPPED card is signed")
        XCTAssertEqual(approveFrames(setup).count, 1)
    }

    func testAnOlderCardArrivingDuringFaceIDDoesNotLetAChangedTappedCardBeSigned() async throws {
        let setup = try await makeSetup()
        await tapAllowWithFaceIDUp(setup)
        setup.source.cards.insert(try ApprovalCardFixtures.wire(try cardObject(id: "card-0")), at: 0)
        setup.source.show(try ApprovalCardFixtures.wire(try cardObject(edit: { $0["nonce"] = "another-nonce" })))

        await passFaceID(setup)

        assertNothingTransmitted(setup)
        XCTAssertEqual(setup.actions.approvalProgress[cardId], .refused(.requestChanged))
    }
}
