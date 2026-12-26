// NostromoKit — CompanionPairingModelTests.swift
//
// The iPhone adds an Apple Watch: Face ID, a signed `device_act_pair_watch`, then the primary's code goes
// to the watch. What these guard:
//   * only a phone that holds Act can add a watch; otherwise it says so in words and asks nothing;
//   * a cancelled Face ID sends nothing and tells the watch nothing;
//   * the frame sent is the daemon's golden shape and its proof verifies over the canonical bytes
//     (kind `pair_watch`, no host, no tag, the nonce as the body), under this phone's own key;
//   * the code reaches the watch only for the request this phone made, and the watch is told exactly
//     the code and its expiry;
//   * the outcome of the pairing is said in words, and an outcome of an earlier request is ignored;
//   * a watch that cannot be handed the code is said so, not shown as "finish on your watch";
//   * a connection lost while a request is out ends it in words and forgets that request.

import XCTest
import CryptoKit
@testable import NostromoKit

private final class FakeWatchCompanionLink: WatchCompanionLink {
    var isWatchPaired = true
    var isWatchAppInstalled = true
    /// What `sendPairing` answers: true = handed to WatchConnectivity, false = nothing was sent.
    var sendPairingResult = true
    private(set) var pairings: [(code: String, expiresAtMs: UInt64)] = []

    func sendPairing(code: String, expiresAtMs: UInt64) -> Bool {
        pairings.append((code, expiresAtMs))
        return sendPairingResult
    }
}

@MainActor
final class CompanionPairingModelTests: XCTestCase {

    private static let nonce = "AAECAwQFBgcICQoLDA0ODw"

    private struct Setup {
        let rig: ActRig
        let link: FakeWatchCompanionLink
        let model: CompanionPairingModel
    }

    private func makeSetup(tier: ActTier? = .act, features: Set<String> = ["act"]) -> Setup {
        let rig = ActRig(features: features)
        rig.transport.primaryHostName = "studio"
        if let tier { rig.feedState(tier: tier, keyId: rig.keyId, hostsAccepted: ["studio"]) }
        let link = FakeWatchCompanionLink()
        let model = CompanionPairingModel(transport: rig.transport, client: rig.client, store: rig.store,
                                          session: rig.session, link: link, makeNonce: { Self.nonce })
        return Setup(rig: rig, link: link, model: model)
    }

    private func fixtureData(_ file: String, from filePath: String = #filePath) throws -> Data {
        var url = URL(fileURLWithPath: filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        url = url.appendingPathComponent("tests/fixtures/watch").appendingPathComponent(file)
        guard FileManager.default.fileExists(atPath: url.path) else {
            XCTFail("fixture not found at \(url.path)")
            throw ActFixtureError.missing
        }
        return try Data(contentsOf: url)
    }

    private func actFixtureObject(_ file: String, from filePath: String = #filePath) throws -> [String: Any] {
        var url = URL(fileURLWithPath: filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        url = url.appendingPathComponent("tests/fixtures/act", isDirectory: true).appendingPathComponent(file)
        guard FileManager.default.fileExists(atPath: url.path) else {
            XCTFail("fixture not found at \(url.path)")
            throw ActFixtureError.missing
        }
        return try actJSONObject(try Data(contentsOf: url))
    }

    private func sentFrames(_ setup: Setup) -> [[String: Any]] { setup.rig.transport.sends("device_act_pair_watch") }

    /// The `device_watch_pairing` golden, answering `id`.
    private func pairingFrame(answering id: String) throws -> HostedServerMsg {
        var object = try actJSONObject(try fixtureData("server-device-watch-pairing.json"))
        object["request_id"] = id
        return ServerMsg.decodeHosted(from: try JSONSerialization.data(withJSONObject: object))
    }

    private func outcomeFrame(_ outcome: String, name: String? = nil, kind: String? = "watch") -> HostedServerMsg {
        var object: [String: Any] = ["type": "device_pair_outcome", "pairing_id": "p-1", "outcome": outcome,
                                     "replaced": false]
        if let name { object["name"] = name }
        if let kind { object["kind"] = kind }
        return ServerMsg.decodeHosted(from: (try? JSONSerialization.data(withJSONObject: object)) ?? Data())
    }

    private func actionId(_ frame: [String: Any]) throws -> String {
        let proof = try XCTUnwrap(frame["proof"] as? [String: Any])
        return try XCTUnwrap(proof["action_id"] as? String)
    }

    /// Adds a watch and returns the sent frame's action id.
    private func addAndSend(_ setup: Setup) async throws -> String {
        await setup.model.addWatch()
        await actEventually("the pairing request is on the wire") { self.sentFrames(setup).count == 1 }
        return try actionId(try XCTUnwrap(sentFrames(setup).first))
    }

    // MARK: - Offered

    func testTheRowIsOfferedOnlyWhenAWatchIsPairedAndTheAppIsInstalled() {
        let setup = makeSetup()
        XCTAssertTrue(setup.model.isOffered)

        setup.link.isWatchPaired = false
        XCTAssertFalse(setup.model.isOffered, "no Apple Watch paired with this iPhone")

        setup.link.isWatchPaired = true
        setup.link.isWatchAppInstalled = false
        XCTAssertFalse(setup.model.isOffered, "the Nostromo watch app is not installed")
    }

    func testThisPhoneHoldsActOnlyAtTheActTier() {
        XCTAssertTrue(makeSetup().model.holdsAct)
        XCTAssertFalse(makeSetup(tier: .watch).model.holdsAct)
        XCTAssertFalse(makeSetup(tier: nil).model.holdsAct)
        XCTAssertFalse(makeSetup(features: []).model.holdsAct, "a primary that does not serve Act")
    }

    // MARK: - Refused up front

    func testAPhoneWithoutActSaysSoAndAsksAndSendsNothing() async {
        let setup = makeSetup(tier: .watch)

        await setup.model.addWatch()

        XCTAssertEqual(setup.model.state, .failed(CompanionPairingCopy.needsAct))
        XCTAssertEqual(setup.rig.authenticator.callCount, 0, "no Face ID for something that cannot be sent")
        XCTAssertTrue(setup.rig.transport.sent.isEmpty)
        XCTAssertTrue(setup.link.pairings.isEmpty)
    }

    func testCancellingFaceIDSendsNothingAndTellsTheWatchNothing() async {
        let setup = makeSetup()
        setup.rig.authenticator.mode = .fail

        await setup.model.addWatch()

        XCTAssertEqual(setup.rig.authenticator.callCount, 1)
        XCTAssertEqual(setup.model.state, .idle)
        XCTAssertTrue(sentFrames(setup).isEmpty)
        XCTAssertTrue(setup.link.pairings.isEmpty)
    }

    func testFaceIDIsAskedWithTheReasonInWords() async throws {
        let setup = makeSetup()

        _ = try await addAndSend(setup)

        XCTAssertEqual(setup.rig.authenticator.reasons, [CompanionPairingCopy.faceIDReason])
    }

    // MARK: - The signed request

    func testOnePairWatchFrameIsSentAndItsProofVerifiesOverTheCanonicalBytes() async throws {
        let setup = makeSetup()

        let id = try await addAndSend(setup)

        XCTAssertEqual(setup.rig.transport.sentTypes.filter { $0.hasPrefix("device_act_") }, ["device_act_pair_watch"])
        let frame = try XCTUnwrap(sentFrames(setup).first)
        XCTAssertEqual(frame["nonce"] as? String, Self.nonce)
        XCTAssertEqual(Set(frame.keys), ["type", "nonce", "proof"], "no host, no tag")
        let proof = try XCTUnwrap(frame["proof"] as? [String: Any])
        XCTAssertTrue(actIsLowercaseUUIDv4(id))
        let at = try XCTUnwrap((proof["created_at_ms"] as? NSNumber)?.uint64Value)
        let sig = try XCTUnwrap(proof["sig"] as? String)
        let bytes = try ActProof.actionBytes(kind: .pairWatch, deviceId: setup.rig.credential.deviceId,
                                             host: "", tag: "", actionId: id, createdAtMs: at,
                                             body: Data(Self.nonce.utf8))
        XCTAssertTrue(actVerifies(signature: sig, over: bytes, publicKeyX963: setup.rig.publicKeyX963))
        XCTAssertEqual(setup.model.state, .requesting)
    }

    func testThePairWatchBodyHashAndSignedBytesAreTheDaemonsCommittedVector() throws {
        let golden = try actFixtureObject("pair_watch_signed_bytes.json")
        func string(_ key: String) throws -> String { try XCTUnwrap(golden[key] as? String, key) }

        let body = ActProof.pairWatchBody(nonce: try string("nonce"))
        let bytes = try ActProof.actionBytes(
            kind: .pairWatch, deviceId: try string("device_id"), host: try string("host"), tag: try string("tag"),
            actionId: try string("action_id"),
            createdAtMs: try XCTUnwrap((golden["created_at_ms"] as? NSNumber)?.uint64Value), body: body)

        XCTAssertEqual(ActKind.pairWatch.rawValue, try string("kind"))
        XCTAssertEqual(String(decoding: body, as: UTF8.self), try string("body"))
        XCTAssertEqual(ActProof.bodyHash(body), try string("body_sha256"))
        let expected = try XCTUnwrap(actBase64urlDecode(try string("bytes_b64")))
        XCTAssertEqual(String(decoding: bytes, as: UTF8.self), String(decoding: expected, as: UTF8.self))
        XCTAssertEqual(bytes, expected)
    }

    func testTheFrameIsTheDaemonsGolden() throws {
        let frame = ClientDeviceActPairWatch(
            nonce: "AAECAwQFBgcICQoLDA0ODw",
            proof: ActProofWire(actionId: "3f1c2a3e-8b4d-4e5f-9a6b-7c8d9e0f1a2b", createdAtMs: 1_733_400_001_000,
                                sig: "MEUCIQDplaceholdersignaturefordecodingtestsonlyAiBwcGxhY2Vob2xkZXI"))

        let encoded = try actJSONObject(try JSONEncoder().encode(frame))
        let golden = try actJSONObject(try fixtureData("client-device-act-pair-watch.json"))

        XCTAssertTrue(NSDictionary(dictionary: encoded).isEqual(to: golden), "\(encoded) vs \(golden)")
    }

    func testTheNonceIsSixteenRandomBytesInBase64urlWithoutPadding() throws {
        let first = CompanionPairingModel.randomNonce()

        XCTAssertEqual(first.count, 22)
        XCTAssertFalse(first.contains("="))
        XCTAssertNil(first.rangeOfCharacter(from: CharacterSet(charactersIn: "+/")))
        XCTAssertEqual(try XCTUnwrap(actBase64urlDecode(first)).count, 16)
        XCTAssertNotEqual(first, CompanionPairingModel.randomNonce(), "fresh each time")
    }

    // MARK: - The code reaches the watch

    func testTheCodeGoesToTheWatchForTheRequestThisPhoneMadeAndNothingElse() async throws {
        let setup = makeSetup()
        let id = try await addAndSend(setup)

        setup.rig.transport.frames.send(try pairingFrame(answering: id))

        await actEventually("the watch is sent the code") { setup.link.pairings.count == 1 }
        XCTAssertEqual(setup.link.pairings.first?.code, "483920")
        XCTAssertEqual(setup.link.pairings.first?.expiresAtMs, 1_733_400_301_000)
        XCTAssertEqual(setup.model.state, .sentToWatch)
    }

    func testACodeForSomeOtherRequestIsNotPassedOn() async throws {
        let setup = makeSetup()
        _ = try await addAndSend(setup)

        setup.rig.transport.frames.send(try pairingFrame(answering: "another-request-entirely"))
        await actSettle()

        XCTAssertTrue(setup.link.pairings.isEmpty)
        XCTAssertEqual(setup.model.state, .requesting)
    }

    func testThePairedOutcomeAfterTheCodeSaysTheWatchWasAdded() async throws {
        let setup = makeSetup()
        let id = try await addAndSend(setup)
        setup.rig.transport.frames.send(try pairingFrame(answering: id))
        await actEventually("sent to the watch") { setup.model.state == .sentToWatch }

        setup.rig.transport.frames.send(outcomeFrame("paired", name: "Apple Watch"))

        await actEventually("paired") { setup.model.state == .paired(name: "Apple Watch") }
        XCTAssertEqual(CompanionPairingCopy.paired(name: "Apple Watch"), "Added Apple Watch")
    }

    func testAnOutcomeWithNoKindIsTreatedAsTheWatchsToo() async throws {
        let setup = makeSetup()
        let id = try await addAndSend(setup)
        setup.rig.transport.frames.send(try pairingFrame(answering: id))
        await actEventually("sent to the watch") { setup.model.state == .sentToWatch }

        setup.rig.transport.frames.send(outcomeFrame("paired", name: "Apple Watch", kind: nil))

        await actEventually("paired") { setup.model.state == .paired(name: "Apple Watch") }
    }

    func testAnOutcomeThatArrivesBeforeTheCodeIsIgnored() async throws {
        let setup = makeSetup()
        let id = try await addAndSend(setup)

        // The cancelled outcome of an earlier request lands first.
        setup.rig.transport.frames.send(outcomeFrame("cancelled"))
        await actSettle()
        XCTAssertEqual(setup.model.state, .requesting, "an old outcome does not end this request")

        setup.rig.transport.frames.send(try pairingFrame(answering: id))
        await actEventually("sent to the watch") { setup.model.state == .sentToWatch }
    }

    func testAnExpiredOrCancelledPairingSaysTheCodeExpired() async throws {
        for outcome in ["expired", "cancelled"] {
            let setup = makeSetup()
            let id = try await addAndSend(setup)
            setup.rig.transport.frames.send(try pairingFrame(answering: id))
            await actEventually("sent to the watch") { setup.model.state == .sentToWatch }

            setup.rig.transport.frames.send(outcomeFrame(outcome))

            await actEventually("expired after \(outcome)") { setup.model.state == .expired }
        }
        XCTAssertEqual(CompanionPairingCopy.expired, "That code has expired. Try again.")
    }

    func testAnyOtherOutcomeIsAFailureInWords() async throws {
        for outcome in ["locked_out", "connection_lost", "failed"] {
            let setup = makeSetup()
            let id = try await addAndSend(setup)
            setup.rig.transport.frames.send(try pairingFrame(answering: id))
            await actEventually("sent to the watch") { setup.model.state == .sentToWatch }

            setup.rig.transport.frames.send(outcomeFrame(outcome))

            await actEventually("failed after \(outcome)") {
                if case .failed = setup.model.state { return true }
                return false
            }
        }
    }

    func testARefusalOfThePairingRequestIsAFailureInWordsNotAWireCode() async throws {
        let setup = makeSetup()
        let id = try await addAndSend(setup)

        setup.rig.transport.frames.send(actResultFrame(id, .refused, host: "", reason: .notAct))

        let expected = CompanionPairingCopy.failed(.notAct)
        await actEventually("failed") { setup.model.state == .failed(expected) }
        XCTAssertFalse(expected.contains("not_act"), "words, never a wire code")
        XCTAssertFalse(expected.isEmpty)
        XCTAssertTrue(setup.link.pairings.isEmpty)
    }

    func testARefusalOfSomeOtherActionIsNotThisRequestsFailure() async throws {
        let setup = makeSetup()
        _ = try await addAndSend(setup)

        setup.rig.transport.frames.send(actResultFrame("some-other-action", .refused, host: "", reason: .notAct))
        await actSettle()

        XCTAssertEqual(setup.model.state, .requesting)
    }

    // MARK: - A watch that cannot be handed the code

    func testAWatchThatCannotBeHandedTheCodeIsSaidSoInsteadOfFinishOnYourWatch() async throws {
        let setup = makeSetup()
        setup.link.sendPairingResult = false
        let id = try await addAndSend(setup)

        setup.rig.transport.frames.send(try pairingFrame(answering: id))

        await actEventually("failed: the watch is not reachable") {
            setup.model.state == .failed(CompanionPairingCopy.watchNotReachable)
        }
        XCTAssertFalse(CompanionPairingCopy.watchNotReachable.isEmpty)
        XCTAssertNotEqual(CompanionPairingCopy.watchNotReachable, CompanionPairingCopy.connectionLost)
        XCTAssertFalse(setup.model.isBusy)
    }

    func testAWatchThatCannotBeHandedTheCodeCanBeResetToTheRow() async throws {
        let setup = makeSetup()
        setup.link.sendPairingResult = false
        let id = try await addAndSend(setup)
        setup.rig.transport.frames.send(try pairingFrame(answering: id))
        await actEventually("failed") { setup.model.state == .failed(CompanionPairingCopy.watchNotReachable) }

        setup.model.reset()

        XCTAssertEqual(setup.model.state, .idle)
    }

    // MARK: - The connection goes down mid-request

    private func connectionDown(_ setup: Setup) { setup.rig.transport.connectedSubject.send(false) }

    func testALostConnectionWhileWaitingForTheCodeEndsTheRequestInWords() async throws {
        let setup = makeSetup()
        _ = try await addAndSend(setup)

        connectionDown(setup)

        await actEventually("failed: connection lost") {
            setup.model.state == .failed(CompanionPairingCopy.connectionLost)
        }
        XCTAssertFalse(CompanionPairingCopy.connectionLost.isEmpty)
        XCTAssertFalse(setup.model.isBusy)
    }

    func testALostConnectionAfterTheCodeWentToTheWatchEndsTheRequestInWords() async throws {
        let setup = makeSetup()
        let id = try await addAndSend(setup)
        setup.rig.transport.frames.send(try pairingFrame(answering: id))
        await actEventually("sent to the watch") { setup.model.state == .sentToWatch }

        connectionDown(setup)

        await actEventually("failed: connection lost") {
            setup.model.state == .failed(CompanionPairingCopy.connectionLost)
        }
        XCTAssertFalse(setup.model.isBusy)
    }

    func testAfterALostConnectionTheCodeOfThatRequestIsNotPassedToTheWatch() async throws {
        let setup = makeSetup()
        let id = try await addAndSend(setup)
        connectionDown(setup)
        await actEventually("failed") { setup.model.state == .failed(CompanionPairingCopy.connectionLost) }

        setup.rig.transport.frames.send(try pairingFrame(answering: id))
        await actSettle()

        XCTAssertTrue(setup.link.pairings.isEmpty, "the request was abandoned")
        XCTAssertEqual(setup.model.state, .failed(CompanionPairingCopy.connectionLost))
    }

    func testTheCodeOfAnAbandonedRequestIsNotPassedOnWhileANewRequestIsOut() async throws {
        let setup = makeSetup()
        let oldId = try await addAndSend(setup)
        connectionDown(setup)
        await actEventually("failed") { setup.model.state == .failed(CompanionPairingCopy.connectionLost) }
        setup.rig.transport.connectedSubject.send(true)
        setup.model.reset()
        await setup.model.addWatch()
        await actEventually("the second pairing request is on the wire") { self.sentFrames(setup).count == 2 }
        let newId = try actionId(try XCTUnwrap(sentFrames(setup).last))
        XCTAssertNotEqual(oldId, newId)
        XCTAssertEqual(setup.model.state, .requesting)

        setup.rig.transport.frames.send(try pairingFrame(answering: oldId))
        await actSettle()
        XCTAssertTrue(setup.link.pairings.isEmpty, "the abandoned request's code is not for this one")
        XCTAssertEqual(setup.model.state, .requesting)

        setup.rig.transport.frames.send(try pairingFrame(answering: newId))
        await actEventually("the new request's code reaches the watch") { setup.link.pairings.count == 1 }
        XCTAssertEqual(setup.model.state, .sentToWatch)
    }

    func testAfterALostConnectionALaterOutcomeDoesNotChangeTheState() async throws {
        let setup = makeSetup()
        let id = try await addAndSend(setup)
        setup.rig.transport.frames.send(try pairingFrame(answering: id))
        await actEventually("sent to the watch") { setup.model.state == .sentToWatch }
        connectionDown(setup)
        await actEventually("failed") { setup.model.state == .failed(CompanionPairingCopy.connectionLost) }

        setup.rig.transport.frames.send(outcomeFrame("paired", name: "Apple Watch"))
        await actSettle()

        XCTAssertEqual(setup.model.state, .failed(CompanionPairingCopy.connectionLost))
    }

    func testAfterALostConnectionResetGoesBackToTheRow() async throws {
        let setup = makeSetup()
        _ = try await addAndSend(setup)
        connectionDown(setup)
        await actEventually("failed") { setup.model.state == .failed(CompanionPairingCopy.connectionLost) }

        setup.model.reset()

        XCTAssertEqual(setup.model.state, .idle)
    }

    func testALostConnectionWhileIdleChangesNothing() async {
        let setup = makeSetup()

        connectionDown(setup)
        await actSettle()

        XCTAssertEqual(setup.model.state, .idle)
    }

    func testALostConnectionAfterTheWatchWasAddedChangesNothing() async throws {
        let setup = makeSetup()
        let id = try await addAndSend(setup)
        setup.rig.transport.frames.send(try pairingFrame(answering: id))
        await actEventually("sent to the watch") { setup.model.state == .sentToWatch }
        setup.rig.transport.frames.send(outcomeFrame("paired", name: "Apple Watch"))
        await actEventually("paired") { setup.model.state == .paired(name: "Apple Watch") }

        connectionDown(setup)
        await actSettle()

        XCTAssertEqual(setup.model.state, .paired(name: "Apple Watch"))
    }

    func testALostConnectionAfterTheCodeExpiredChangesNothing() async throws {
        let setup = makeSetup()
        let id = try await addAndSend(setup)
        setup.rig.transport.frames.send(try pairingFrame(answering: id))
        await actEventually("sent to the watch") { setup.model.state == .sentToWatch }
        setup.rig.transport.frames.send(outcomeFrame("expired"))
        await actEventually("expired") { setup.model.state == .expired }

        connectionDown(setup)
        await actSettle()

        XCTAssertEqual(setup.model.state, .expired)
    }

    func testALostConnectionDoesNotReplaceAFailureAlreadySaid() async throws {
        let setup = makeSetup()
        let id = try await addAndSend(setup)
        setup.rig.transport.frames.send(actResultFrame(id, .refused, host: "", reason: .notAct))
        let refusal = CompanionPairingCopy.failed(.notAct)
        await actEventually("failed") { setup.model.state == .failed(refusal) }

        connectionDown(setup)
        await actSettle()

        XCTAssertEqual(setup.model.state, .failed(refusal))
    }
}
