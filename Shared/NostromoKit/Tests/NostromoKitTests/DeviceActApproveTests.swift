// NostromoKit — DeviceActApproveTests.swift
//
// Allow once and Deny of a waiting tool-permission prompt, signed on the phone. The whole stack is
// real except the edges (software key, fake authenticator, fake transport, hand-moved clocks). What
// these guard:
//   * the signed bytes of an approve are the daemon's golden bytes, the frame is the golden frame,
//     and every signature verifies under the device's key;
//   * what is signed and sent is the digest the phone computed from what it drew, never the frame's;
//   * Allow asks for Face ID afresh EVERY time, with a context that is never the Act session's, and
//     cancelling sends nothing; Deny asks nothing inside an open session and opens one otherwise;
//   * an answer is good for 60 s from its signature: a reconnect inside the minute re-sends the same
//     bytes, one after it says Expired and sends nothing;
//   * every result and refusal the host can send has its words; Allow cannot be asked for on a card
//     that does not allow it; there are exactly two answers.
//
// Allow re-checks the store's CURRENT card after Face ID (`approvalSource`): here that source is a box
// every `liveCard` is put into, so the card tapped is the card still waiting, unless a test changes it
// (the withdrawn / replaced / closed cases live in `ApprovalRecheckAfterFaceIDTests`).

import XCTest
import CryptoKit
import LocalAuthentication
@testable import NostromoKit

@MainActor
final class DeviceActApproveTests: XCTestCase {

    private struct Setup {
        let rig: ActRig
        let actions: HostedChatActions
    }

    /// What the store currently holds: every `liveCard` is shown here.
    private let source = ApprovalSourceBox()

    private func makeSetup() async -> Setup {
        let rig = ActRig()
        rig.putAtAct(hostsAccepted: ["kobe"])
        let actions = await rig.makeActions(host: "kobe", tag: "cody-1")
        actions.update(chatCurrent: true, gateOpen: true)
        source.install(on: actions)
        return Setup(rig: rig, actions: actions)
    }

    // MARK: Helpers

    private func fixtureObject(_ file: String, from filePath: String = #filePath) throws -> [String: Any] {
        var url = URL(fileURLWithPath: filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        url = url.appendingPathComponent("tests/fixtures/act", isDirectory: true).appendingPathComponent(file)
        guard FileManager.default.fileExists(atPath: url.path) else {
            XCTFail("fixture not found at \(url.path)")
            throw ActFixtureError.missing
        }
        return try actJSONObject(try Data(contentsOf: url))
    }

    /// A card inside its lifetime on the rig's clock. `digestOK: false` makes the frame's `card_digest`
    /// differ from the digest the phone computes.
    private func liveCard(id: String = "card-1", denyOnly: String? = nil, digestOK: Bool = true,
                          gate: ApprovalsGate = .open) throws -> ApprovalCardModel {
        var card = try ApprovalCardFixtures.card("plain-bash")
        card["card_id"] = id
        card["stall_id"] = "stall-\(id)"
        card["created_at_ms"] = ActRig.serverTimeMs - 1_000
        card["deadline_at_ms"] = ActRig.serverTimeMs + 900_000
        if let denyOnly { card["deny_only"] = denyOnly }
        if digestOK {
            card = try ApprovalCardFixtures.consistent(card)
        } else {
            card["card_digest"] = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
        }
        let model = try ApprovalCardFixtures.model(card, gate: gate)
        source.show(model)
        return model
    }

    private func approveFrames(_ setup: Setup) -> [[String: Any]] {
        setup.rig.transport.sends("device_act_approve")
    }

    private func proofFields(_ frame: [String: Any]) throws -> (id: String, at: UInt64, sig: String) {
        let wire = try XCTUnwrap(frame["proof"] as? [String: Any])
        return (try XCTUnwrap(wire["action_id"] as? String),
                try XCTUnwrap((wire["created_at_ms"] as? NSNumber)?.uint64Value),
                try XCTUnwrap(wire["sig"] as? String))
    }

    private func assertSigned(_ frame: [String: Any], card: ApprovalCardModel, choice: ApprovalChoice, rig: ActRig,
                              file: StaticString = #filePath, line: UInt = #line) throws {
        let proof = try proofFields(frame)
        let body = ActProof.approveBody(cardId: card.card.cardId, cardDigest: card.localDigest,
                                        answer: choice, nonce: card.card.nonce)
        let bytes = try ActProof.actionBytes(kind: .approve, deviceId: rig.credential.deviceId, host: "kobe",
                                             tag: "cody-1", actionId: proof.id, createdAtMs: proof.at, body: body)
        XCTAssertTrue(actVerifies(signature: proof.sig, over: bytes, publicKeyX963: rig.publicKeyX963),
                      "the signature verifies over the approve bytes", file: file, line: line)
    }

    private func waitUntilSent(_ setup: Setup, _ cardId: String, _ choice: ApprovalChoice,
                               file: StaticString = #filePath, line: UInt = #line) async {
        await actEventually("the \(choice) of \(cardId) is sent", file: file, line: line) {
            setup.actions.approvalProgress[cardId] == .sent(choice)
        }
    }

    // MARK: - The goldens

    func testTheSignedBytesAreTheDaemonsGoldenBytes() throws {
        let golden = try fixtureObject("approve-signed-bytes.json")
        func string(_ key: String) throws -> String { try XCTUnwrap(golden[key] as? String, key) }

        let body = ActProof.approveBody(cardId: try string("card_id"), cardDigest: try string("card_digest"),
                                        answer: .allowOnce, nonce: try string("nonce"))
        let bytes = try ActProof.actionBytes(
            kind: .approve, deviceId: try string("device_id"), host: try string("host"), tag: try string("tag"),
            actionId: try string("action_id"),
            createdAtMs: try XCTUnwrap((golden["created_at_ms"] as? NSNumber)?.uint64Value), body: body)

        XCTAssertEqual(String(decoding: body, as: UTF8.self), try string("body"))
        XCTAssertEqual(ActProof.bodyHash(body), try string("body_sha256"))
        let expected = try XCTUnwrap(actBase64urlDecode(try string("bytes_b64")))
        XCTAssertEqual(String(decoding: bytes, as: UTF8.self), String(decoding: expected, as: UTF8.self))
        XCTAssertEqual(bytes, expected)
        XCTAssertEqual(ActKind.approve.rawValue, try string("kind"))
    }

    func testTheGoldenApproveBodyUsesTheDigestOfTheGoldenCard() throws {
        let golden = try fixtureObject("approve-signed-bytes.json")
        let model = try ApprovalCardFixtures.model(named: "plain-bash")

        XCTAssertEqual(model.card.cardId, golden["card_id"] as? String)
        XCTAssertEqual(model.card.nonce, golden["nonce"] as? String)
        XCTAssertEqual(model.localDigest, golden["card_digest"] as? String)
    }

    func testTheApproveFrameIsWhatTheGoldenFrameSays() throws {
        let golden = try fixtureObject("client-device-act-approve.json")
        let proof = try XCTUnwrap(golden["proof"] as? [String: Any])
        let frame = ClientDeviceActApprove(
            host: "kobe", tag: "cody-1", cardId: "G5X3W8X4UJph3MYy9hcCffQ4X15WKTlA7eq5Llb_vkc",
            cardDigest: "6NXjSPaS0aE4SuoZtZCJ0gQ6hCM6xiV_emjjUgPnRVE", nonce: "AAECAwQFBgcICQoLDA0ODw",
            answer: ApprovalChoice.allowOnce.rawValue,
            proof: ActProofWire(actionId: try XCTUnwrap(proof["action_id"] as? String),
                                createdAtMs: try XCTUnwrap((proof["created_at_ms"] as? NSNumber)?.uint64Value),
                                sig: try XCTUnwrap(proof["sig"] as? String)))

        let encoded = try actJSONObject(try JSONEncoder().encode(frame))

        XCTAssertTrue(NSDictionary(dictionary: encoded).isEqual(to: golden), "\(encoded) != \(golden)")
    }

    func testEveryApproveResultGoldenDecodesToItsOwnStateAndReason() throws {
        let golden = try fixtureObject("server-device-act-result-approve.json")
        let expected: [String: (ActResultState, ActRefusalReason?, String?, String?)] = [
            "answered": (.answered, nil, "Rivera iPhone", "allow_once"),
            "answered_elsewhere_by_a_device": (.answeredElsewhere, nil, "Second iPad", "allow_once"),
            "answered_elsewhere_by_the_mac": (.answeredElsewhere, nil, "kobe", "deny"),
            "approvals_off": (.refused, .approvalsOff, nil, nil),
            "deny_only": (.refused, .denyOnly, nil, nil),
            "not_pending": (.refused, .notPending, nil, nil),
            "request_changed": (.refused, .requestChanged, nil, nil),
            "timed_out": (.refused, .timedOut, nil, nil),
        ]
        XCTAssertEqual(Set(golden.keys), Set(expected.keys), "the golden holds exactly the cases expected here")

        for (name, want) in expected {
            let object = try XCTUnwrap(golden[name] as? [String: Any], name)
            let frame = ServerMsg.decodeHosted(from: try JSONSerialization.data(withJSONObject: object))
            XCTAssertEqual(frame.host, "kobe", name)
            guard case .deviceActResult(let result) = frame.msg else { XCTFail("\(name) did not decode as a result"); continue }
            XCTAssertEqual(result.actionId, "6f1c2a3e-8b4d-4e5f-9a6b-7c8d9e0f1a2b", name)
            XCTAssertEqual(result.state, want.0, name)
            XCTAssertEqual(result.reason, want.1, name)
            XCTAssertEqual(result.by, want.2, name)
            XCTAssertEqual(result.choice, want.3, name)
        }
    }

    func testThereAreExactlyTwoAnswersAndTheyAreTheOnesTheHostKnows() {
        // An exhaustive switch: a third case would not compile here.
        func wire(_ choice: ApprovalChoice) -> String {
            switch choice {
            case .allowOnce: return "allow_once"
            case .deny:      return "deny"
            }
        }

        XCTAssertEqual(ApprovalChoice.allowOnce.rawValue, wire(.allowOnce))
        XCTAssertEqual(ApprovalChoice.deny.rawValue, wire(.deny))
        XCTAssertNil(ApprovalChoice(rawValue: "allow_always"))
        XCTAssertNil(ApprovalChoice(rawValue: "allow_session"))
    }

    // MARK: - Signing

    func testASignedApproveVerifiesUnderTheDevicesKeyAndCarriesTheAnswer() async throws {
        let setup = await makeSetup()
        let card = try liveCard()

        let envelope = try setup.rig.client.signApprove(host: "kobe", tag: "cody-1", card: card,
                                                        answer: .deny, signer: setup.rig.ownSigner)
        XCTAssertNil(setup.rig.client.transmit(envelope), "an approve needs no unlocked Act session")

        let frame = try XCTUnwrap(approveFrames(setup).first)
        XCTAssertEqual(frame["host"] as? String, "kobe")
        XCTAssertEqual(frame["tag"] as? String, "cody-1")
        XCTAssertEqual(frame["card_id"] as? String, "card-1")
        XCTAssertEqual(frame["nonce"] as? String, card.card.nonce)
        XCTAssertEqual(frame["answer"] as? String, "deny")
        XCTAssertEqual(try proofFields(frame).id, envelope.actionId)
        XCTAssertTrue(actIsLowercaseUUIDv4(envelope.actionId))
        try assertSigned(frame, card: card, choice: .deny, rig: setup.rig)
    }

    func testTheSignedBodyAndTheFrameCarryTheDigestThePhoneComputedNotTheFrames() async throws {
        let setup = await makeSetup()
        let card = try liveCard(digestOK: false)
        XCTAssertNotEqual(card.localDigest, card.card.cardDigest)
        XCTAssertFalse(card.allowAvailable(atMs: ActRig.serverTimeMs))

        // Forced through the signer even though the card does not allow Allow: the digest still is the local one.
        let envelope = try setup.rig.client.signApprove(host: "kobe", tag: "cody-1", card: card,
                                                        answer: .allowOnce, signer: setup.rig.ownSigner)
        setup.rig.client.transmit(envelope)

        let frame = try XCTUnwrap(approveFrames(setup).first)
        XCTAssertEqual(frame["card_digest"] as? String, card.localDigest)
        XCTAssertNotEqual(frame["card_digest"] as? String, card.card.cardDigest)
        try assertSigned(frame, card: card, choice: .allowOnce, rig: setup.rig)

        // And the signature does not verify over a body that held the frame's digest.
        let proof = try proofFields(frame)
        let claimed = ActProof.approveBody(cardId: card.card.cardId, cardDigest: card.card.cardDigest,
                                           answer: .allowOnce, nonce: card.card.nonce)
        let claimedBytes = try ActProof.actionBytes(kind: .approve, deviceId: setup.rig.credential.deviceId,
                                                    host: "kobe", tag: "cody-1", actionId: proof.id,
                                                    createdAtMs: proof.at, body: claimed)
        XCTAssertFalse(actVerifies(signature: proof.sig, over: claimedBytes, publicKeyX963: setup.rig.publicKeyX963))
    }

    func testADenyOfACardWhoseDigestDoesNotMatchSignsTheLocalDigest() async throws {
        let setup = await makeSetup()
        let card = try liveCard(digestOK: false)

        XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .deny), .started)
        await waitUntilSent(setup, "card-1", .deny)

        let frame = try XCTUnwrap(approveFrames(setup).first)
        XCTAssertEqual(frame["card_digest"] as? String, card.localDigest)
        try assertSigned(frame, card: card, choice: .deny, rig: setup.rig)
    }

    func testTheClockStampsAnApproveWithThePrimarysTime() async throws {
        let setup = await makeSetup()
        let card = try liveCard()

        let envelope = try setup.rig.client.signApprove(host: "kobe", tag: "cody-1", card: card,
                                                        answer: .deny, signer: setup.rig.ownSigner)

        XCTAssertEqual(envelope.createdAtMs, ActRig.serverTimeMs)
        XCTAssertEqual(envelope.kind, .approve)
    }

    // MARK: - Allow asks afresh

    func testAllowAsksForAFreshAuthenticationEvenWithAnOpenSession() async throws {
        let setup = await makeSetup()
        await setup.rig.unlock()
        let card = try liveCard()
        let auth = setup.rig.authenticator
        XCTAssertEqual(auth.callCount, 1, "the session's own prompt")

        XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .allowOnce), .started)
        await waitUntilSent(setup, "card-1", .allowOnce)

        XCTAssertEqual(auth.callCount, 2, "Allow asked again although a session was open")
        XCTAssertEqual(auth.contexts.count, 2)
        XCTAssertFalse(auth.contexts[0] === auth.contexts[1], "the session's context is not reused")
        XCTAssertEqual(auth.contexts[0].invalidateCount, 0, "the session is untouched")
        XCTAssertEqual(auth.contexts[1].invalidateCount, 1, "the context of one Allow is dropped after its signature")
        XCTAssertEqual(auth.reasons.last, "Allow Cody to run Bash on kobe")
        XCTAssertTrue(setup.rig.session.isUnlocked)

        let frame = try XCTUnwrap(approveFrames(setup).first)
        XCTAssertEqual(frame["answer"] as? String, "allow_once")
        try assertSigned(frame, card: card, choice: .allowOnce, rig: setup.rig)
    }

    func testEveryAllowAsksAgain() async throws {
        let setup = await makeSetup()
        let auth = setup.rig.authenticator
        let first = try liveCard(id: "card-1")
        let second = try liveCard(id: "card-2")

        XCTAssertEqual(setup.actions.answerApproval(card: first, answer: .allowOnce), .started)
        await waitUntilSent(setup, "card-1", .allowOnce)
        XCTAssertEqual(auth.callCount, 1)
        // The host took the first answer, so its stall ended and the second card is now the current one.
        source.cards.removeAll { $0.cardId == "card-1" }

        XCTAssertEqual(setup.actions.answerApproval(card: second, answer: .allowOnce), .started)
        await waitUntilSent(setup, "card-2", .allowOnce)

        XCTAssertEqual(auth.callCount, 2)
        XCTAssertFalse(auth.contexts[0] === auth.contexts[1])
        XCTAssertEqual(approveFrames(setup).count, 2)
        XCTAssertFalse(setup.rig.session.isUnlocked, "an Allow is proven by its own prompt, it opens no Act session")
    }

    func testAnAllowThatIsFailedOrCancelledSendsNothingAndLeavesTheCardAsItWas() async throws {
        let setup = await makeSetup()
        let card = try liveCard()
        setup.rig.authenticator.mode = .fail

        XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .allowOnce), .started)
        await actEventually("the progress is cleared") { setup.actions.approvalProgress["card-1"] == nil }
        await actSettle()

        XCTAssertTrue(setup.rig.transport.sentTypes.isEmpty)
        XCTAssertNil(setup.actions.approvalStatusText(cardId: "card-1", denyOnly: nil))

        // Cancelled while the prompt is up: the card is busy meanwhile, and clean after.
        setup.rig.authenticator.mode = .suspend
        XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .allowOnce), .started)
        await actEventually("the prompt is up") { setup.rig.authenticator.pendingCount == 1 }
        XCTAssertEqual(setup.actions.approvalProgress["card-1"], .authenticating)
        XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .allowOnce), .busy)
        XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .deny), .busy)

        setup.rig.authenticator.resumePending(with: nil)
        await actEventually("the progress is cleared again") { setup.actions.approvalProgress["card-1"] == nil }
        await actSettle()

        XCTAssertTrue(setup.rig.transport.sentTypes.isEmpty)
        setup.rig.authenticator.mode = .succeed
        XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .deny), .started, "the card can still be answered")
    }

    // MARK: - Deny

    func testADenyInsideAnOpenSessionAsksNothingMore() async throws {
        let setup = await makeSetup()
        await setup.rig.unlock()
        let card = try liveCard()

        XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .deny), .started)
        await waitUntilSent(setup, "card-1", .deny)

        XCTAssertEqual(setup.rig.authenticator.callCount, 1, "only the session's own prompt")
        let frame = try XCTUnwrap(approveFrames(setup).first)
        XCTAssertEqual(frame["answer"] as? String, "deny")
        try assertSigned(frame, card: card, choice: .deny, rig: setup.rig)
    }

    func testADenyWithNoSessionOpensOneWithOnePrompt() async throws {
        let setup = await makeSetup()
        let card = try liveCard()
        XCTAssertFalse(setup.rig.session.isUnlocked)

        XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .deny), .started)
        await waitUntilSent(setup, "card-1", .deny)

        XCTAssertEqual(setup.rig.authenticator.callCount, 1)
        XCTAssertEqual(setup.rig.authenticator.reasons, ["Unlock sending from this device"])
        XCTAssertTrue(setup.rig.session.isUnlocked)
        XCTAssertEqual(approveFrames(setup).count, 1)
    }

    func testADenyWhoseAuthenticationFailsSendsNothingAndClearsTheProgress() async throws {
        let setup = await makeSetup()
        let card = try liveCard()
        setup.rig.authenticator.mode = .fail

        XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .deny), .started)
        await actEventually("the progress is cleared") { setup.actions.approvalProgress["card-1"] == nil }
        await actSettle()

        XCTAssertTrue(setup.rig.transport.sentTypes.isEmpty)
    }

    // MARK: - Refused up front

    func testAllowIsRefusedForACardThatDoesNotAllowItAndNothingIsAsked() async throws {
        let setup = await makeSetup()
        let denyOnly = try liveCard(denyOnly: "secret")
        let wrongDigest = try liveCard(id: "card-2", digestOK: false)
        let gateClosed = try liveCard(id: "card-3", gate: .switchedOff)

        for card in [denyOnly, wrongDigest, gateClosed] {
            XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .allowOnce), .unavailable, card.card.cardId)
        }
        await actSettle()

        XCTAssertEqual(setup.rig.authenticator.callCount, 0)
        XCTAssertTrue(setup.rig.transport.sentTypes.isEmpty)
        XCTAssertTrue(setup.actions.approvalProgress.isEmpty)
    }

    func testADenyOfADenyOnlyCardIsAllowed() async throws {
        let setup = await makeSetup()
        let card = try liveCard(denyOnly: "remote_command")

        XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .deny), .started)
        await waitUntilSent(setup, "card-1", .deny)

        XCTAssertEqual(approveFrames(setup).count, 1)
    }

    func testNothingCanBeAnsweredWhileTheFocusGateIsClosedOrTheChatIsNotCurrent() async throws {
        let setup = await makeSetup()
        let card = try liveCard()

        setup.actions.update(chatCurrent: true, gateOpen: false)
        XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .deny), .unavailable)

        setup.actions.update(chatCurrent: false, gateOpen: true)
        XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .deny), .unavailable)

        let closed = try liveCard(id: "card-2", gate: .focusClosed)
        setup.actions.update(chatCurrent: true, gateOpen: true)
        XCTAssertEqual(setup.actions.answerApproval(card: closed, answer: .deny), .unavailable)
        await actSettle()
        XCTAssertTrue(setup.rig.transport.sentTypes.isEmpty)
    }

    func testASecondTapOnACardWithAnAnswerInFlightIsBusy() async throws {
        let setup = await makeSetup()
        let card = try liveCard()
        XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .deny), .started)
        await waitUntilSent(setup, "card-1", .deny)

        XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .deny), .busy)
        XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .allowOnce), .busy)

        XCTAssertEqual(approveFrames(setup).count, 1)
        XCTAssertEqual(setup.actions.approvalStatusText(cardId: "card-1", denyOnly: nil), "Sent")
    }

    func testAnAnswerWithNoLinkIsNotSentAndSaysSoAndIsNeverSentLater() async throws {
        let setup = await makeSetup()
        let card = try liveCard()
        await setup.rig.setConnected(false)

        XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .deny), .started)
        await actEventually("the answer is not sent") { setup.actions.approvalProgress["card-1"] == .notSent(.noConnection) }

        XCTAssertEqual(setup.actions.approvalStatusText(cardId: "card-1", denyOnly: nil), "No connection")
        await setup.rig.setConnected(true)
        await actSettle()
        XCTAssertTrue(approveFrames(setup).isEmpty, "nothing goes without a tap")
    }

    // MARK: - The minute

    func testAnAnswerThatCouldNotBeSentWithinAMinuteIsExpiredAndNeverSent() async throws {
        let setup = await makeSetup()
        let card = try liveCard()
        XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .allowOnce), .started)
        await waitUntilSent(setup, "card-1", .allowOnce)
        XCTAssertEqual(approveFrames(setup).count, 1)

        await setup.rig.setConnected(false)
        setup.rig.time.advance(seconds: 61)
        await setup.rig.setConnected(true)

        XCTAssertEqual(setup.actions.approvalProgress["card-1"], .expired)
        XCTAssertEqual(setup.actions.approvalStatusText(cardId: "card-1", denyOnly: nil),
                       "Expired: not sent within 1 minute")
        XCTAssertEqual(approveFrames(setup).count, 1, "nothing was re-sent")
    }

    func testAReconnectInsideTheMinuteSendsTheIdenticalBytesAgain() async throws {
        let setup = await makeSetup()
        let card = try liveCard()
        XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .deny), .started)
        await waitUntilSent(setup, "card-1", .deny)

        await setup.rig.setConnected(false)
        setup.rig.time.advance(seconds: 30)
        await setup.rig.setConnected(true)

        let sent = setup.rig.transport.sendData("device_act_approve")
        XCTAssertEqual(sent.count, 2)
        XCTAssertEqual(sent[0], sent[1], "same action id, same created_at_ms, same signature")
        XCTAssertEqual(setup.actions.approvalProgress["card-1"], .sent(.deny))
    }

    func testTheApproveWindowIsSixtySecondsOfMonotonicTime() {
        let time = ActTestTime()
        let clock = time.makeClock()
        let signedAt = clock.now()

        XCTAssertEqual(ActClock.approveWindow, .seconds(60))
        time.advance(seconds: 59)
        XCTAssertTrue(clock.isWithinApproveWindow(since: signedAt))
        time.advance(seconds: 2)
        XCTAssertFalse(clock.isWithinApproveWindow(since: signedAt))
    }

    // MARK: - What the card says of each result

    private func lastActionId(_ setup: Setup) throws -> String {
        try proofFields(try XCTUnwrap(approveFrames(setup).last)).id
    }

    func testEveryRefusalHasItsWordsOnTheCard() async throws {
        let setup = await makeSetup()
        let card = try liveCard(denyOnly: "secret")
        let table: [(ActRefusalReason, ApprovalDenyOnly?, String)] = [
            (.approvalsOff, nil, "Approvals from devices are off on kobe"),
            (.requestChanged, nil, "This request changed: look again"),
            (.screenLeft, nil, "You left this screen, so nothing was sent. Open it again to answer."),
            (.timedOut, nil, "Timed out on kobe"),
            (.expired, nil, "Expired: not sent within 1 minute"),
            (.denyOnly, .secret, "Contains something that looks like a secret: Allow it on kobe"),
            (.denyOnly, nil, "This kind of request stays on kobe"),
            (.notPending, nil, "This request is no longer waiting"),
            (.notAccepted, nil, "kobe has not accepted this Ada's iPhone"),
            (.revoked, nil, "Revoked on this device"),
            (.focusClosed, nil, "Approve it on kobe: this session is kept on kobe"),
            (.clockSkew, nil, "This device's clock is out of step with kobe. Check the date and time."),
        ]

        for (index, row) in table.enumerated() {
            XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .deny), .started, "\(row.0)")
            await actEventually("the deny \(index + 1) is sent") { self.approveFrames(setup).count == index + 1
                && setup.actions.approvalProgress["card-1"] == .sent(.deny) }
            let id = try lastActionId(setup)

            setup.actions.handle(actResultFrame(id, .refused, host: "kobe", reason: row.0))

            XCTAssertEqual(setup.actions.approvalProgress["card-1"], .refused(row.0), "\(row.0)")
            XCTAssertEqual(setup.actions.approvalStatusText(cardId: "card-1", denyOnly: row.1), row.2, "\(row.0)")
        }
    }

    func testAnAllowTheHostAppliedSaysAllowedFromThisDevice() async throws {
        let setup = await makeSetup()
        let card = try liveCard()
        XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .allowOnce), .started)
        await waitUntilSent(setup, "card-1", .allowOnce)

        setup.actions.handle(actResultFrame(try lastActionId(setup), .answered, host: "kobe",
                                            by: "Ada's iPhone", choice: "allow_once"))

        XCTAssertEqual(setup.actions.approvalProgress["card-1"], .answered(.allowOnce))
        XCTAssertEqual(setup.actions.approvalStatusText(cardId: "card-1", denyOnly: nil), "Allowed from Ada's iPhone")
    }

    func testADenyTheHostAppliedSaysDeniedFromThisDevice() async throws {
        let setup = await makeSetup()
        let card = try liveCard()
        XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .deny), .started)
        await waitUntilSent(setup, "card-1", .deny)

        setup.actions.handle(actResultFrame(try lastActionId(setup), .answered, host: "kobe",
                                            by: "Ada's iPhone", choice: "deny"))

        XCTAssertEqual(setup.actions.approvalProgress["card-1"], .answered(.deny))
        XCTAssertEqual(setup.actions.approvalStatusText(cardId: "card-1", denyOnly: nil), "Denied from Ada's iPhone")
    }

    func testAnAnswerSomeoneElseGaveFirstSaysWhoAnsweredIt() async throws {
        let setup = await makeSetup()
        let card = try liveCard()
        XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .deny), .started)
        await waitUntilSent(setup, "card-1", .deny)

        setup.actions.handle(actResultFrame(try lastActionId(setup), .answeredElsewhere, host: "kobe",
                                            by: "Second iPad", choice: "allow_once"))

        XCTAssertEqual(setup.actions.approvalProgress["card-1"], .answeredElsewhere(by: "Second iPad"))
        XCTAssertEqual(setup.actions.approvalStatusText(cardId: "card-1", denyOnly: nil), "Answered on Second iPad")
    }

    func testAnAnswerTheMacGaveFirstSaysItWasAnsweredOnTheMac() async throws {
        let setup = await makeSetup()
        let card = try liveCard()
        XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .allowOnce), .started)
        await waitUntilSent(setup, "card-1", .allowOnce)

        setup.actions.handle(actResultFrame(try lastActionId(setup), .answeredElsewhere, host: "kobe",
                                            by: "kobe", choice: "deny"))

        XCTAssertEqual(setup.actions.approvalStatusText(cardId: "card-1", denyOnly: nil), "Answered on kobe")
    }

    func testAResultForAnUnknownActionChangesNothing() async throws {
        let setup = await makeSetup()
        let card = try liveCard()
        XCTAssertEqual(setup.actions.answerApproval(card: card, answer: .deny), .started)
        await waitUntilSent(setup, "card-1", .deny)

        setup.actions.handle(actResultFrame("00000000-0000-4000-8000-000000000000", .answered, host: "kobe",
                                            by: "Ada's iPhone", choice: "deny"))

        XCTAssertEqual(setup.actions.approvalProgress["card-1"], .sent(.deny))
    }
}
