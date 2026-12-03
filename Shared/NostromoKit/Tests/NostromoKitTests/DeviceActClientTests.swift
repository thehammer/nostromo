// NostromoKit — DeviceActClientTests.swift
//
// The one client that may put an Act verb on the socket, and the guards in front of it. What these
// guard:
//   * a send, stop or answer goes only when the app is active, the Act session is unlocked, the link
//     is up and the primary's Welcome lists "act"; each missing piece sends NOTHING and the refusal
//     names it; with all four exactly one frame goes;
//   * a status read and the grant's confirmation need no unlocked session, but do need the app
//     active, the link up and the "act" feature; a status read is chunked at 20 ids a frame;
//   * a signed action re-sent is the identical bytes (same action id, same created_at_ms, same
//     signature); every signed frame verifies with CryptoKit over the canonical bytes built from the
//     frame's own fields, under the device's key; an action is stamped with the primary's clock.

import XCTest
import CryptoKit
import LocalAuthentication
@testable import NostromoKit

@MainActor
final class DeviceActClientTests: XCTestCase {

    private let key = QuestionKey(toolUseId: "toolu_01AskDb", turnId: "t7", blockIndex: 1)
    private let option = QuestionOption(index: 1, label: "SQLite")

    private func envelope(_ rig: ActRig, text: String = "Run the tests again, please.") throws -> ActEnvelope {
        try rig.client.signSend(host: "studio", tag: "cody-1", text: text, signer: rig.ownSigner)
    }

    private func proof(of frame: [String: Any]) throws -> (id: String, at: UInt64, sig: String) {
        let wire = try XCTUnwrap(frame["proof"] as? [String: Any])
        return (try XCTUnwrap(wire["action_id"] as? String),
                try XCTUnwrap((wire["created_at_ms"] as? NSNumber)?.uint64Value),
                try XCTUnwrap(wire["sig"] as? String))
    }

    // MARK: - The guards on a state-changing verb

    func testNothingGoesWhileTheAppIsNotActive() async throws {
        let rig = ActRig(active: false)        // the scene phase is the session's default, .inactive
        await rig.unlock()
        let signed = try envelope(rig)

        XCTAssertEqual(rig.session.scenePhase, .inactive)
        XCTAssertEqual(rig.client.transmit(signed), .notActive)
        XCTAssertEqual(rig.client.refusal, .notActive)
        XCTAssertTrue(rig.transport.sent.isEmpty)
    }

    func testNothingGoesWhileTheAppIsInTheBackground() async throws {
        let rig = ActRig()
        await rig.unlock()
        let signed = try envelope(rig)

        rig.session.scenePhaseChanged(to: .background)

        XCTAssertNotNil(rig.client.transmit(signed))
        XCTAssertTrue(rig.transport.sent.isEmpty)
    }

    func testNothingGoesWhileTheActSessionIsLocked() throws {
        let rig = ActRig()
        let signed = try envelope(rig)

        XCTAssertFalse(rig.session.isUnlocked)
        XCTAssertEqual(rig.client.transmit(signed), .locked)
        XCTAssertEqual(rig.client.refusal, .locked)
        XCTAssertTrue(rig.transport.sent.isEmpty)
    }

    func testNothingGoesWhileTheTransportIsDisconnected() async throws {
        let rig = ActRig()
        await rig.unlock()
        let signed = try envelope(rig)

        rig.transport.connectedSubject.send(false)

        XCTAssertEqual(rig.client.transmit(signed), .disconnected)
        XCTAssertTrue(rig.transport.sent.isEmpty)
    }

    func testNothingGoesWhenThePrimaryDoesNotListAct() async throws {
        let rig = ActRig()
        await rig.unlock()
        let signed = try envelope(rig)

        rig.transport.features = ["ws", "pair", "hosts"]

        XCTAssertEqual(rig.client.transmit(signed), .noActFeature)
        XCTAssertFalse(rig.client.primaryServesAct)
        XCTAssertTrue(rig.transport.sent.isEmpty)
    }

    func testWithActiveUnlockedConnectedAndTheFeatureExactlyOneFrameGoes() async throws {
        let rig = ActRig()
        await rig.unlock()
        let signed = try envelope(rig)

        XCTAssertNil(rig.client.refusal)
        XCTAssertTrue(rig.client.primaryServesAct)
        XCTAssertNil(rig.client.transmit(signed))

        XCTAssertEqual(rig.transport.sentTypes, ["device_act_send"])
        let frame = try XCTUnwrap(rig.transport.sent.first)
        XCTAssertEqual(frame["host"] as? String, "studio")
        XCTAssertEqual(frame["tag"] as? String, "cody-1")
        XCTAssertEqual(frame["text"] as? String, "Run the tests again, please.")
        XCTAssertEqual(try proof(of: frame).id, signed.actionId)
    }

    func testAStopAndAnAnswerAreHeldToTheSameGuards() async throws {
        let rig = ActRig()
        let stop = try rig.client.signStop(host: "studio", tag: "cody-1", turnId: "t7", signer: rig.ownSigner)
        let answer = try rig.client.signAnswer(host: "studio", tag: "cody-1", question: key, option: option,
                                               signer: rig.ownSigner)

        XCTAssertEqual(rig.client.transmit(stop), .locked)
        XCTAssertEqual(rig.client.transmit(answer), .locked)
        XCTAssertTrue(rig.transport.sent.isEmpty)

        await rig.unlock()
        XCTAssertNil(rig.client.transmit(stop))
        XCTAssertNil(rig.client.transmit(answer))
        XCTAssertEqual(rig.transport.sentTypes, ["device_act_stop", "device_act_answer"])
    }

    // MARK: - Reads: the status and the grant's confirmation

    func testAStatusReadNeedsNoUnlockedSessionButGoesWhenActiveConnectedAndFeatured() {
        let rig = ActRig()
        XCTAssertFalse(rig.session.isUnlocked)

        XCTAssertNil(rig.client.requestStatus(host: "studio", actionIds: ["a", "b"]))

        XCTAssertEqual(rig.transport.sentTypes, ["device_act_status"])
        let frame = rig.transport.sent[0]
        XCTAssertEqual(frame["host"] as? String, "studio")
        XCTAssertEqual(frame["action_ids"] as? [String], ["a", "b"])
    }

    func testAStatusReadIsRefusedWhenNotActiveNotConnectedOrNotFeatured() {
        let inactive = ActRig(active: false)
        XCTAssertEqual(inactive.client.requestStatus(host: "studio", actionIds: ["a"]), .notActive)
        XCTAssertTrue(inactive.transport.sent.isEmpty)

        let down = ActRig(connected: false)
        XCTAssertEqual(down.client.requestStatus(host: "studio", actionIds: ["a"]), .disconnected)
        XCTAssertTrue(down.transport.sent.isEmpty)

        let plain = ActRig(features: ["ws"])
        XCTAssertEqual(plain.client.requestStatus(host: "studio", actionIds: ["a"]), .noActFeature)
        XCTAssertTrue(plain.transport.sent.isEmpty)
    }

    func testTheGrantsConfirmationNeedsNoUnlockedSessionButGoesWhenActiveConnectedAndFeatured() throws {
        let rig = ActRig()
        let signer = rig.ownSigner

        XCTAssertNil(rig.client.confirmGrant(grantId: "grant-1", publicKey: signer.publicKeyX963,
                                             signature: Data([1, 2, 3])))

        XCTAssertEqual(rig.transport.sentTypes, ["device_act_confirm"])
        let frame = rig.transport.sent[0]
        XCTAssertEqual(frame["grant_id"] as? String, "grant-1")
        XCTAssertEqual(actBase64urlDecode(try XCTUnwrap(frame["public_key"] as? String)), signer.publicKeyX963)
        XCTAssertEqual(actBase64urlDecode(try XCTUnwrap(frame["signature"] as? String)), Data([1, 2, 3]))
    }

    func testTheGrantsConfirmationIsRefusedWhenNotActiveNotConnectedOrNotFeatured() {
        let bytes = Data([1])
        let inactive = ActRig(active: false)
        XCTAssertEqual(inactive.client.confirmGrant(grantId: "g", publicKey: bytes, signature: bytes), .notActive)
        XCTAssertTrue(inactive.transport.sent.isEmpty)

        let down = ActRig(connected: false)
        XCTAssertEqual(down.client.confirmGrant(grantId: "g", publicKey: bytes, signature: bytes), .disconnected)
        XCTAssertTrue(down.transport.sent.isEmpty)

        let plain = ActRig(features: [])
        XCTAssertEqual(plain.client.confirmGrant(grantId: "g", publicKey: bytes, signature: bytes), .noActFeature)
        XCTAssertTrue(plain.transport.sent.isEmpty)
    }

    func testAStatusReadWithMoreThanTwentyIdsIsChunkedIntoFramesOfAtMostTwenty() {
        let rig = ActRig()
        let ids = (0..<45).map { "id-\($0)" }

        XCTAssertNil(rig.client.requestStatus(host: "studio", actionIds: ids))

        let frames = rig.transport.sends("device_act_status")
        XCTAssertEqual(frames.count, 3)
        let chunks = frames.map { $0["action_ids"] as? [String] ?? [] }
        XCTAssertEqual(chunks.map(\.count), [20, 20, 5])
        XCTAssertEqual(chunks.flatMap { $0 }, ids, "every id once, in order")
        for frame in frames { XCTAssertEqual(frame["host"] as? String, "studio") }
    }

    func testAStatusReadOfExactlyTwentyIdsIsOneFrameAndTwentyOneIsTwo() {
        let rig = ActRig()

        rig.client.requestStatus(host: "studio", actionIds: (0..<20).map { "a\($0)" })
        XCTAssertEqual(rig.transport.sends("device_act_status").count, 1)

        rig.transport.clearSent()
        rig.client.requestStatus(host: "studio", actionIds: (0..<21).map { "a\($0)" })
        XCTAssertEqual(rig.transport.sends("device_act_status").map { ($0["action_ids"] as? [String] ?? []).count },
                       [20, 1])
    }

    // MARK: - Re-sending is the same bytes

    func testSendingTheSameEnvelopeAgainSendsByteIdenticalJSON() async throws {
        let rig = ActRig()
        await rig.unlock()
        let signed = try envelope(rig)

        XCTAssertNil(rig.client.transmit(signed))
        rig.time.advance(seconds: 30)
        XCTAssertNil(rig.client.transmit(signed))

        let frames = rig.transport.sendData("device_act_send")
        XCTAssertEqual(frames.count, 2)
        XCTAssertEqual(frames[0], frames[1], "same action id, same created_at_ms, same signature")
    }

    func testTwoSignedActionsHaveDifferentIdsAndLowercaseUUIDs() throws {
        let rig = ActRig()

        let first = try envelope(rig)
        let second = try envelope(rig)

        XCTAssertNotEqual(first.actionId, second.actionId)
        XCTAssertTrue(actIsLowercaseUUIDv4(first.actionId))
        XCTAssertTrue(actIsLowercaseUUIDv4(second.actionId))
    }

    // MARK: - Signed frames verify

    func testTheSignedSendVerifiesOverTheCanonicalBytesBuiltFromTheFramesOwnFields() async throws {
        let rig = ActRig()
        await rig.unlock()
        let text = "Run the tests again, please. \u{1F44D}\u{1F3FD}"
        XCTAssertNil(rig.client.transmit(try envelope(rig, text: text)))

        let frame = try XCTUnwrap(rig.transport.sends("device_act_send").first)
        let fields = try proof(of: frame)
        let bytes = try ActProof.actionBytes(
            kind: .send, deviceId: rig.credential.deviceId, host: try XCTUnwrap(frame["host"] as? String),
            tag: try XCTUnwrap(frame["tag"] as? String), actionId: fields.id, createdAtMs: fields.at,
            body: ActProof.sendBody(text: try XCTUnwrap(frame["text"] as? String)))

        XCTAssertEqual(frame["text"] as? String, text)
        XCTAssertTrue(actVerifies(signature: fields.sig, over: bytes, publicKeyX963: rig.publicKeyX963))
    }

    func testTheSignedStopVerifiesWithAndWithoutATurnId() async throws {
        let rig = ActRig()
        await rig.unlock()
        let withTurn = try rig.client.signStop(host: "studio", tag: "cody-1", turnId: "t7", signer: rig.ownSigner)
        let withoutTurn = try rig.client.signStop(host: "studio", tag: "cody-1", turnId: nil, signer: rig.ownSigner)
        XCTAssertNil(rig.client.transmit(withTurn))
        XCTAssertNil(rig.client.transmit(withoutTurn))

        let frames = rig.transport.sends("device_act_stop")
        XCTAssertEqual(frames.count, 2)
        for frame in frames {
            let fields = try proof(of: frame)
            let bytes = try ActProof.actionBytes(
                kind: .stop, deviceId: rig.credential.deviceId, host: try XCTUnwrap(frame["host"] as? String),
                tag: try XCTUnwrap(frame["tag"] as? String), actionId: fields.id, createdAtMs: fields.at,
                body: ActProof.stopBody(turnId: frame["turn_id"] as? String))
            XCTAssertTrue(actVerifies(signature: fields.sig, over: bytes, publicKeyX963: rig.publicKeyX963))
        }
        XCTAssertEqual(frames[0]["turn_id"] as? String, "t7")
        XCTAssertNil(frames[1]["turn_id"] as? String)
    }

    func testTheSignedAnswerCarriesTheQuestionAndTheChoiceAndVerifies() async throws {
        let rig = ActRig()
        await rig.unlock()
        XCTAssertNil(rig.client.transmit(try rig.client.signAnswer(
            host: "studio", tag: "cody-1", question: key, option: option, signer: rig.ownSigner)))

        let frame = try XCTUnwrap(rig.transport.sends("device_act_answer").first)
        XCTAssertEqual(frame["tool_use_id"] as? String, "toolu_01AskDb")
        XCTAssertEqual(frame["turn_id"] as? String, "t7")
        XCTAssertEqual(frame["block_index"] as? Int, 1)
        XCTAssertEqual(frame["option_index"] as? Int, 1)
        XCTAssertEqual(frame["option_label"] as? String, "SQLite")
        let fields = try proof(of: frame)
        let body = ActProof.answerBody(
            toolUseId: frame["tool_use_id"] as? String, turnId: try XCTUnwrap(frame["turn_id"] as? String),
            blockIndex: try XCTUnwrap(frame["block_index"] as? Int),
            optionIndex: try XCTUnwrap(frame["option_index"] as? Int),
            optionLabel: try XCTUnwrap(frame["option_label"] as? String))
        let bytes = try ActProof.actionBytes(
            kind: .answer, deviceId: rig.credential.deviceId, host: try XCTUnwrap(frame["host"] as? String),
            tag: try XCTUnwrap(frame["tag"] as? String), actionId: fields.id, createdAtMs: fields.at, body: body)
        XCTAssertTrue(actVerifies(signature: fields.sig, over: bytes, publicKeyX963: rig.publicKeyX963))
    }

    func testAnAnswerForACardWithNoToolUseIdVerifiesToo() async throws {
        let rig = ActRig()
        await rig.unlock()
        let card = QuestionKey(toolUseId: nil, turnId: "t9", blockIndex: 0)
        XCTAssertNil(rig.client.transmit(try rig.client.signAnswer(
            host: "studio", tag: "cody-1", question: card, option: QuestionOption(index: 2, label: "Postgres"),
            signer: rig.ownSigner)))

        let frame = try XCTUnwrap(rig.transport.sends("device_act_answer").first)
        let fields = try proof(of: frame)
        let body = ActProof.answerBody(toolUseId: nil, turnId: "t9", blockIndex: 0, optionIndex: 2,
                                       optionLabel: "Postgres")
        let bytes = try ActProof.actionBytes(kind: .answer, deviceId: rig.credential.deviceId, host: "studio",
                                             tag: "cody-1", actionId: fields.id, createdAtMs: fields.at, body: body)
        XCTAssertTrue(actVerifies(signature: fields.sig, over: bytes, publicKeyX963: rig.publicKeyX963))
    }

    func testASignatureFromAnotherKeyDoesNotVerifyUnderTheDevicesKey() async throws {
        let rig = ActRig()
        let stranger = try SoftwareActKeyStore().create(policy: .biometryBound, context: LAContext())
        let signed = try rig.client.signSend(host: "studio", tag: "cody-1", text: "hi", signer: stranger)
        await rig.unlock()
        XCTAssertNil(rig.client.transmit(signed))

        let frame = try XCTUnwrap(rig.transport.sends("device_act_send").first)
        let fields = try proof(of: frame)
        let bytes = try ActProof.actionBytes(kind: .send, deviceId: rig.credential.deviceId, host: "studio",
                                             tag: "cody-1", actionId: fields.id, createdAtMs: fields.at,
                                             body: ActProof.sendBody(text: "hi"))
        XCTAssertFalse(actVerifies(signature: fields.sig, over: bytes, publicKeyX963: rig.publicKeyX963))
        XCTAssertTrue(actVerifies(signature: fields.sig, over: bytes, publicKeyX963: stranger.publicKeyX963))
    }

    // MARK: - The primary's clock

    func testAnActionIsStampedWithThePrimarysTimeCarriedForwardByTheMonotonicClock() throws {
        let rig = ActRig()
        rig.feedState(tier: .act, keyId: rig.keyId, hostsAccepted: ["studio"], serverTimeMs: 1_795_000_000_000)
        rig.time.advance(seconds: 7)

        let signed = try envelope(rig)

        XCTAssertEqual(signed.createdAtMs, 1_795_000_007_000)
    }

    func testSigningWithNoDeviceIdentityFails() throws {
        let rig = ActRig(hasCredential: false)

        XCTAssertThrowsError(try rig.client.signSend(host: "studio", tag: "cody-1", text: "hi",
                                                     signer: rig.ownSigner)) {
            XCTAssertEqual($0 as? ActSignError, .noIdentity)
        }
    }

    func testAControlCharacterInTheHostOrTagIsRefusedAtSigning() throws {
        let rig = ActRig()

        XCTAssertThrowsError(try rig.client.signSend(host: "stu\ndio", tag: "cody-1", text: "hi",
                                                     signer: rig.ownSigner)) {
            XCTAssertEqual($0 as? ActProofError, .controlCharacter)
        }
        XCTAssertThrowsError(try rig.client.signStop(host: "studio", tag: "co\ndy", turnId: nil,
                                                     signer: rig.ownSigner)) {
            XCTAssertEqual($0 as? ActProofError, .controlCharacter)
        }
    }
}
