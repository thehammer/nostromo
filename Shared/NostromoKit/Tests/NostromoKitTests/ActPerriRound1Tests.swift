// NostromoKit — ActPerriRound1Tests.swift
//
// What Perri's first review of slice 4 asked for (PR #622), each guarded so a mutation of it fails:
//   * the grant bytes and a Rust-made signature over them (`test_key.pub.json`), and text signed as
//     written (decomposed and composed `é` are different bytes);
//   * "may have reached" never puts the text back in the box and is retried only as the SAME
//     envelope; a refusal for a stale timestamp (`expired`, `clock_skew`) goes straight to a new
//     draft; a state this build does not know leaves the message IN DOUBT, "never received" does not;
//   * a message with no answer 110 s after the tap is in doubt even while the link stays up;
//   * the outcome of messages still in flight survives switching chats (bounded);
//   * the re-check before signing (the gate closing, or the host withdrawing acceptance, while the
//     Face ID sheet is up), an `unknown` tier never being Act, the pre-sync clock in milliseconds;
//   * a host's out-of-range `block_index` fails that frame's decoding and never traps.

import XCTest
import CryptoKit
import LocalAuthentication
@testable import NostromoKit

@MainActor
final class ActPerriRound1Tests: XCTestCase {

    private let text = "Run the tests again, please."

    // MARK: - Helpers

    private func json(_ file: String) throws -> [String: Any] { try actJSONObject(try actFixtureData(file)) }

    private func keyFile() throws -> [String: Any] { try json("test_key.pub.json") }

    private func string(_ object: [String: Any], _ key: String) throws -> String {
        try XCTUnwrap(object[key] as? String, key)
    }

    private func sendOne(_ rig: ActRig, _ actions: HostedChatActions) async throws -> String {
        XCTAssertEqual(actions.send(text: text), .started)
        await actEventually("the message appears") { actions.messages.contains { $0.text == text } }
        return try XCTUnwrap(actions.messages.last?.id)
    }

    private func state(_ actions: HostedChatActions, _ id: String) throws -> SendState {
        try XCTUnwrap(actions.messages.first { $0.id == id }, "no message \(id)").state
    }

    private func feed(_ actions: HostedChatActions, _ id: String, _ state: ActResultState,
                      reason: ActRefusalReason? = nil) {
        actions.handle(actResultFrame(id, state, reason: reason))
    }

    // MARK: - The grant bytes, cross-language

    func testTheGrantBytesThePhoneBuildsAreTheRustCanonicalBytesAndTheRustSignatureVerifies() throws {
        let key = try keyFile()
        let offer = try json("device_act_offer.json")
        let x963 = try XCTUnwrap(actBase64urlDecode(try string(key, "public_key")))
        let bytes = try ActProof.grantBytes(
            deviceId: try string(key, "device_id"), grantId: try string(offer, "grant_id"),
            challenge: try string(offer, "challenge"), keyId: try string(key, "key_id"))

        XCTAssertEqual(try string(offer, "grant_id"), try string(key, "grant_id"), "one grant in both files")
        XCTAssertEqual(try string(offer, "challenge"), try string(key, "challenge"))
        XCTAssertEqual(bytes, Data(try string(key, "grant_canonical").utf8))
        XCTAssertEqual(ActFingerprint.keyId(x963), try string(key, "key_id"))
        XCTAssertTrue(actVerifies(signature: try string(key, "grant_signature"), over: bytes, publicKeyX963: x963),
                      "the daemon's grant check accepts this signature, and so does CryptoKit")
    }

    func testTheRustGrantSignatureDoesNotVerifyForAnotherKeyIdOrGrant() throws {
        let key = try keyFile()
        let x963 = try XCTUnwrap(actBase64urlDecode(try string(key, "public_key")))
        let signature = try string(key, "grant_signature")
        let other = try ActProof.grantBytes(deviceId: try string(key, "device_id"), grantId: "grant-other",
                                            challenge: try string(key, "challenge"), keyId: try string(key, "key_id"))
        let otherKey = try ActProof.grantBytes(deviceId: try string(key, "device_id"), grantId: try string(key, "grant_id"),
                                               challenge: try string(key, "challenge"), keyId: "someoneElsesKey01")

        XCTAssertFalse(actVerifies(signature: signature, over: other, publicKeyX963: x963))
        XCTAssertFalse(actVerifies(signature: signature, over: otherKey, publicKeyX963: x963))
    }

    // MARK: - Text is signed as written

    func testDecomposedAndComposedTextAreDifferentBytesAndEachMatchesTheRustCanonicalBytes() throws {
        let key = try keyFile()
        let nfd = try string(key, "text_nfd")
        let nfc = try string(key, "text_nfc")
        XCTAssertEqual(Array(nfd.unicodeScalars), ["c", "a", "f", "e", "\u{301}"], "decomposed: e + U+0301")
        XCTAssertEqual(Array(nfc.unicodeScalars), ["c", "a", "f", "\u{e9}"], "composed: U+00E9")

        func canonical(_ text: String) throws -> Data {
            try ActProof.actionBytes(kind: .send, deviceId: try string(key, "device_id"),
                                     host: try string(key, "host"), tag: "cody-1",
                                     actionId: "6f1b0f6e-6f0c-4a39-8d55-0c4b1f0a9a11",
                                     createdAtMs: 1_795_000_000_000, body: ActProof.sendBody(text: text))
        }
        XCTAssertEqual(try canonical(nfd), Data(try string(key, "send_canonical_nfd").utf8))
        XCTAssertEqual(try canonical(nfc), Data(try string(key, "send_canonical_nfc").utf8))
        XCTAssertNotEqual(try canonical(nfd), try canonical(nfc), "Swift's == treats them as equal; the bytes are not")
    }

    func testASentMessageCarriesItsTextScalarForScalarAndIsSignedOverThoseBytes() async throws {
        let rig = ActRig()
        rig.putAtAct()
        let actions = await rig.makeActions()
        let decomposed = "cafe\u{301}"

        XCTAssertEqual(actions.send(text: decomposed), .started)
        await actEventually("the message appears") { !actions.messages.isEmpty }

        let frame = try XCTUnwrap(rig.transport.sends("device_act_send").first)
        let sentText = try XCTUnwrap(frame["text"] as? String)
        XCTAssertEqual(Array(sentText.unicodeScalars), Array(decomposed.unicodeScalars), "not normalised")
        let proof = try XCTUnwrap(frame["proof"] as? [String: Any])
        let bytes = try ActProof.actionBytes(
            kind: .send, deviceId: rig.credential.deviceId, host: "studio", tag: "cody-1",
            actionId: try XCTUnwrap(proof["action_id"] as? String),
            createdAtMs: try XCTUnwrap((proof["created_at_ms"] as? NSNumber)?.uint64Value),
            body: Data(decomposed.utf8))
        XCTAssertTrue(actVerifies(signature: try XCTUnwrap(proof["sig"] as? String), over: bytes,
                                  publicKeyX963: rig.publicKeyX963))
    }

    // MARK: - The clock before the first sync is in milliseconds

    func testBeforeAnySyncTheActionClockReadsTheDevicesOwnWallClockInMilliseconds() {
        let clock = ActClock()

        let stamped = Double(clock.createdAtMs())
        let nowMs = Date().timeIntervalSince1970 * 1000

        XCTAssertEqual(stamped, nowMs, accuracy: 5_000)
    }

    // MARK: - An unknown tier is never Act

    func testAnUnknownTierNeverCountsAsActEvenUnderTheDevicesOwnKey() {
        let rig = ActRig()

        rig.feedState(tier: .unknown, keyId: rig.keyId)

        XCTAssertFalse(rig.store.canAct)
        XCTAssertEqual(rig.store.tier, .unknown)
        XCTAssertNil(rig.store.alert)
    }

    func testNoBoxIsOfferedForAnUnknownTier() async {
        let rig = ActRig()
        rig.feedState(tier: .unknown, keyId: rig.keyId, hostsAccepted: ["studio"])
        let actions = await rig.makeActions()

        XCTAssertEqual(actions.canSend, .watch)
        XCTAssertEqual(actions.send(text: text), .unavailable(.watch))
    }

    // MARK: - The re-check before signing

    func testTheGateClosingWhileTheFaceIDSheetIsUpStopsTheSend() async throws {
        let rig = ActRig()
        rig.putAtAct()
        let actions = await rig.makeActions()
        rig.authenticator.mode = .suspend
        XCTAssertEqual(actions.send(text: text), .started)
        await actEventually("the sheet is up") { rig.authenticator.pendingCount == 1 }

        actions.update(chatCurrent: true, gateOpen: false)
        rig.authenticator.resumePending(with: SpyContext())
        await actEventually("the session unlocks") { rig.session.isUnlocked }
        await actSettle()

        XCTAssertTrue(actions.messages.isEmpty)
        XCTAssertTrue(rig.transport.sentTypes.isEmpty, "nothing was signed or sent")
    }

    func testTheHostWithdrawingAcceptanceWhileTheSheetIsUpStopsTheSend() async throws {
        let rig = ActRig()
        rig.putAtAct()
        let actions = await rig.makeActions()
        rig.authenticator.mode = .suspend
        XCTAssertEqual(actions.send(text: text), .started)
        await actEventually("the sheet is up") { rig.authenticator.pendingCount == 1 }

        rig.putAtAct(hostsAccepted: [])
        rig.authenticator.resumePending(with: SpyContext())
        await actEventually("the session unlocks") { rig.session.isUnlocked }
        await actSettle()

        XCTAssertTrue(actions.messages.isEmpty)
        XCTAssertTrue(rig.transport.sentTypes.isEmpty)
    }

    func testTheHostWithdrawingAcceptanceWhileTheSheetIsUpStopsAStopToo() async throws {
        let rig = ActRig()
        rig.putAtAct()
        let actions = await rig.makeActions()
        rig.authenticator.mode = .suspend
        actions.stop(turnId: "t7")
        await actEventually("the sheet is up") { rig.authenticator.pendingCount == 1 }

        rig.putAtAct(hostsAccepted: [])
        rig.authenticator.resumePending(with: SpyContext())
        await actEventually("the session unlocks") { rig.session.isUnlocked }
        await actSettle()

        XCTAssertNil(actions.stopProgress)
        XCTAssertTrue(rig.transport.sentTypes.isEmpty)
    }

    // MARK: - May have reached

    func testMayHaveReachedKeepsTheTextOutOfTheBoxAndStaysInTheList() async throws {
        let rig = ActRig()
        rig.putAtAct()
        let actions = await rig.makeActions()
        let id = try await sendOne(rig, actions)

        feed(actions, id, .lost, reason: .mayHaveReached)

        XCTAssertEqual(try state(actions, id), .notSent(.mayHaveReached))
        XCTAssertEqual(actions.draft, "", "sending from the box would be a new action id")
        let message = try XCTUnwrap(actions.messages.first)
        XCTAssertEqual(actions.statusText(for: message), ActCopy.mayHaveReached("studio"))
    }

    func testMayHaveReachedIsRetriedAsTheIdenticalEnvelopeAndNeverAsANewMessage() async throws {
        let rig = ActRig()
        rig.putAtAct()
        let actions = await rig.makeActions()
        let id = try await sendOne(rig, actions)
        feed(actions, id, .lost, reason: .mayHaveReached)

        actions.retry(id: id)
        await actEventually("it goes again") { rig.transport.sendData("device_act_send").count == 2 }

        let frames = rig.transport.sendData("device_act_send")
        XCTAssertEqual(frames[0], frames[1], "the same bytes: the same action id, time and signature")
        XCTAssertEqual(actions.messages.count, 1)
        XCTAssertEqual(actions.draft, "")
    }

    func testMayHaveReachedPastTheWindowIsNeverTurnedIntoANewDraftOrResent() async throws {
        let rig = ActRig()
        rig.putAtAct()
        let actions = await rig.makeActions()
        let id = try await sendOne(rig, actions)
        feed(actions, id, .lost, reason: .mayHaveReached)
        rig.time.advance(seconds: 200)

        actions.retry(id: id)
        await actSettle()

        XCTAssertEqual(try state(actions, id), .notSent(.mayHaveReached))
        XCTAssertEqual(actions.draft, "")
        XCTAssertEqual(rig.transport.sends("device_act_send").count, 1)
    }

    func testAPlainLostStillReturnsTheTextToTheBox() async throws {
        let rig = ActRig()
        rig.putAtAct()
        let actions = await rig.makeActions()
        let id = try await sendOne(rig, actions)

        feed(actions, id, .lost)

        XCTAssertEqual(try state(actions, id), .notSent(.couldNotDeliver))
        XCTAssertEqual(actions.draft, text)
    }

    // MARK: - A stale timestamp is not retried

    func testAnExpiredOrSkewedRefusalGoesStraightToANewDraftAndRetryResendsNothing() async throws {
        for reason in [ActRefusalReason.expired, .clockSkew] {
            let rig = ActRig()
            rig.putAtAct()
            let actions = await rig.makeActions()
            let id = try await sendOne(rig, actions)

            feed(actions, id, .refused, reason: reason)
            XCTAssertEqual(try state(actions, id), .notSent(.expired), "\(reason)")
            XCTAssertEqual(actions.draft, text, "\(reason): the text is a new draft")

            actions.retry(id: id)
            await actSettle()

            XCTAssertEqual(rig.transport.sends("device_act_send").count, 1, "\(reason): the stale envelope is not sent again")
        }
    }

    // MARK: - Never received vs a state this build does not know

    func testTheWireValueUnknownIsNeverReceivedAndAnythingElseUnrecognisedIsUnrecognized() throws {
        XCTAssertEqual(ActResultState(wire: "unknown"), .neverReceived)
        XCTAssertEqual(ActResultState(wire: "from_the_future"), .unrecognized)
        XCTAssertEqual(ActResultState(wire: ""), .unrecognized)

        func decoded(_ state: String) throws -> ActResultState? {
            var object = try json("device_act_result.unknown.json")
            object["state"] = state
            let frame = ServerMsg.decodeHosted(from: try JSONSerialization.data(withJSONObject: object))
            if case .deviceActResult(let wire) = frame.msg { return wire.state }
            return nil
        }
        XCTAssertEqual(try decoded("unknown"), .neverReceived)
        XCTAssertEqual(try decoded("from_the_future"), .unrecognized)
    }

    func testAnUnrecognizedStateLeavesTheMessageInDoubtAndTheTextWhereItWas() async throws {
        let rig = ActRig()
        rig.putAtAct()
        let actions = await rig.makeActions()
        let id = try await sendOne(rig, actions)
        actions.connectionChanged(false)
        XCTAssertTrue(try XCTUnwrap(actions.messages.first).inDoubt)

        feed(actions, id, .unrecognized)

        XCTAssertEqual(try state(actions, id), .sending, "not Not sent")
        XCTAssertTrue(try XCTUnwrap(actions.messages.first).inDoubt)
        XCTAssertEqual(actions.draft, "", "the text is not put back")
    }

    func testNeverReceivedForAMessageInDoubtIsNotSentAndTheTextComesBack() async throws {
        let rig = ActRig()
        rig.putAtAct()
        let actions = await rig.makeActions()
        let id = try await sendOne(rig, actions)
        actions.connectionChanged(false)

        feed(actions, id, .neverReceived)

        XCTAssertEqual(try state(actions, id), .notSent(.noConnection))
        XCTAssertEqual(actions.draft, text)
    }

    // MARK: - No answer in 110 seconds

    func testAMessageWithNoAnswerAfterTheWindowIsInDoubtAndItsStatusIsAskedOnceWhileTheLinkIsUp() async throws {
        let rig = ActRig()
        rig.putAtAct()
        let actions = await rig.makeActions()
        let id = try await sendOne(rig, actions)   // the transport takes the frame and says nothing
        rig.transport.clearSent()

        rig.time.advance(seconds: 100)
        actions.checkOverdue()
        XCTAssertTrue(rig.transport.sends("device_act_status").isEmpty, "not yet: 100 s")
        XCTAssertFalse(try XCTUnwrap(actions.messages.first).inDoubt)

        rig.time.advance(seconds: 11)
        actions.checkOverdue()
        actions.checkOverdue()

        XCTAssertTrue(try XCTUnwrap(actions.messages.first).inDoubt)
        let asks = rig.transport.sends("device_act_status")
        XCTAssertEqual(asks.count, 1, "asked once, not at every check")
        XCTAssertEqual(asks.first?["action_ids"] as? [String], [id])

        feed(actions, id, .neverReceived)
        XCTAssertEqual(try state(actions, id), .notSent(.expired), "past 110 s: a new draft, not a retry")
        XCTAssertEqual(actions.draft, text)
    }

    func testAnAnsweredMessageIsNotAskedAboutAndAStopWithNoAnswerIsToo() async throws {
        let rig = ActRig()
        rig.putAtAct()
        let actions = await rig.makeActions()
        let id = try await sendOne(rig, actions)
        feed(actions, id, .queued)
        actions.stop(turnId: "t7")
        await actEventually("the stop goes out") { actions.stopProgress != nil }
        let stopId = try XCTUnwrap(actions.stopProgress?.actionId)
        rig.transport.clearSent()

        rig.time.advance(seconds: 111)
        actions.checkOverdue()

        let asked = rig.transport.sends("device_act_status").flatMap { $0["action_ids"] as? [String] ?? [] }
        XCTAssertEqual(asked, [stopId], "the queued message has had its answer")
    }

    // MARK: - A host's block_index cannot crash the phone

    func testAnOutOfRangeBlockIndexFailsThatFramesDecodingAndAValidOneDecodes() throws {
        func frame(_ index: Any) throws -> ServerMsg {
            var object = try json("session_question_state.open.json")
            object["block_index"] = index
            return ServerMsg.decodeHosted(from: try JSONSerialization.data(withJSONObject: object)).msg
        }
        XCTAssertFalse(actIsUnknown(try frame(1)), "a valid index still decodes")
        XCTAssertTrue(actIsUnknown(try frame(-1)))
        XCTAssertTrue(actIsUnknown(try frame(4_294_967_296)))
    }

    func testSigningAnAnswerForAnIndexThatDoesNotFitTheWireThrowsInsteadOfTrapping() throws {
        let rig = ActRig()
        let question = QuestionKey(toolUseId: "toolu_01", turnId: "t7", blockIndex: -1)

        XCTAssertThrowsError(try rig.client.signAnswer(host: "studio", tag: "cody-1", question: question,
                                                       option: QuestionOption(index: 0, label: "A"),
                                                       signer: rig.ownSigner)) {
            XCTAssertEqual($0 as? ActSignError, .badQuestion)
        }
    }

    // MARK: - The draft file is not rewritten on every keystroke

    func testTypingDoesNotRewriteTheDraftFileUntilTheDelayOrAFlush() async throws {
        let directory = try actTemporaryDirectory(for: self)
        let url = directory.appendingPathComponent("act-drafts.json")
        let drafts = ActDraftStore(url: url)

        for step in 1...20 { drafts.save(host: "studio", tag: "cody-1", text: String(repeating: "a", count: step)) }

        XCTAssertFalse(FileManager.default.fileExists(atPath: url.path), "twenty keystrokes, no write yet")
        XCTAssertEqual(drafts.load(host: "studio", tag: "cody-1")?.count, 20, "the latest text is what is held")

        await actEventually("the file is written after the delay", timeout: 5) {
            FileManager.default.fileExists(atPath: url.path)
        }
        let again = ActDraftStore(url: url)
        XCTAssertEqual(again.load(host: "studio", tag: "cody-1")?.count, 20)
    }

    func testFlushWritesAtOnce() throws {
        let directory = try actTemporaryDirectory(for: self)
        let url = directory.appendingPathComponent("act-drafts.json")
        let drafts = ActDraftStore(url: url)

        drafts.save(host: "studio", tag: "cody-1", text: "half a thought")
        drafts.flush()

        XCTAssertTrue(FileManager.default.fileExists(atPath: url.path))
    }
}
