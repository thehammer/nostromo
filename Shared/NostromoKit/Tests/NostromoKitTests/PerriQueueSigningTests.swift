// NostromoKit — PerriQueueSigningTests.swift
//
// A defer, ignore, hold or unhide of a PR, signed on the phone (`device_act_perri_queue`). What these
// guard:
//   * the signed body, its hash and the whole canonical action are byte for byte the daemon's goldens
//     (`tests/fixtures/act/perri-queue-signed-bytes.json`), for each of the four verbs;
//   * the frame the phone sends is the daemon's golden frame
//     (`tests/fixtures/act/client-device-act-perri-queue.json`), key for key and value for value;
//   * a flag the person did not touch is the daemon's default (on) in the signed body and absent from
//     the frame, and one they switched off is `0` in the body and `false` in the frame;
//   * a signed action verifies under the device's key over the golden bytes, is signed for the host
//     it names and the tag `perri`, and needs no unlocked Act session to go;
//   * the verb is one the WebSocket may carry.

import XCTest
@testable import NostromoKit

@MainActor
final class PerriQueueSigningTests: XCTestCase {

    // MARK: - The golden cases

    private struct Case {
        let name: String
        let op: PerriQueueVerb
        let reason: String?
        let deferredTo: String?
        let until: String?
        let flags: PerriQueueFlags
    }

    private let repo = "example-org/app"
    private let number = 102

    /// The four goldens, with the inputs the daemon's generator used.
    private var cases: [Case] {
        [
            Case(name: "defer", op: .deferPR, reason: "waiting on the schema review", deferredTo: "dave",
                 until: "2026-12-22", flags: PerriQueueFlags(resurfaceOnNewHead: false)),
            Case(name: "hold", op: .hold, reason: "parked until the schema lands", deferredTo: nil, until: nil,
                 flags: PerriQueueFlags()),
            Case(name: "ignore", op: .ignore, reason: "not mine to review", deferredTo: nil, until: nil,
                 flags: PerriQueueFlags(untilHeadChanges: false)),
            Case(name: "unhide", op: .unhide, reason: nil, deferredTo: nil, until: nil, flags: PerriQueueFlags()),
        ]
    }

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

    private func signedBody(_ c: Case) -> Data {
        ActProof.perriQueueBody(op: c.op, repo: repo, number: number, until: c.until, flags: c.flags,
                                reason: c.reason, deferredTo: c.deferredTo)
    }

    private func frameObject(_ frame: ClientDeviceActPerriQueue) throws -> [String: Any] {
        try actJSONObject(try JSONEncoder().encode(frame))
    }

    private func equal(_ a: [String: Any], _ b: [String: Any]) -> Bool { NSDictionary(dictionary: a).isEqual(to: b) }

    private func withoutProof(_ object: [String: Any]) -> [String: Any] {
        var copy = object
        copy.removeValue(forKey: "proof")
        return copy
    }

    // MARK: - The signed bytes

    func testTheSignedBodyHashAndBytesOfEachVerbAreTheDaemonsGoldens() throws {
        let golden = try fixtureObject("perri-queue-signed-bytes.json")
        func string(_ object: [String: Any], _ key: String) throws -> String {
            try XCTUnwrap(object[key] as? String, key)
        }
        let goldenCases = try XCTUnwrap(golden["cases"] as? [String: Any])
        XCTAssertEqual(Set(goldenCases.keys), Set(cases.map(\.name)), "the golden holds exactly the four verbs")
        XCTAssertEqual(ActKind.perriQueue.rawValue, try string(golden, "kind"))
        XCTAssertEqual(ActProof.perriQueueTag, try string(golden, "tag"))

        for c in cases {
            let expected = try XCTUnwrap(goldenCases[c.name] as? [String: Any], c.name)
            let body = signedBody(c)
            let bytes = try ActProof.actionBytes(
                kind: .perriQueue, deviceId: try string(golden, "device_id"), host: try string(golden, "host"),
                tag: try string(golden, "tag"), actionId: try string(golden, "action_id"),
                createdAtMs: try XCTUnwrap((golden["created_at_ms"] as? NSNumber)?.uint64Value), body: body)

            XCTAssertEqual(String(decoding: body, as: UTF8.self), try string(expected, "body"), "\(c.name) body")
            XCTAssertEqual(ActProof.bodyHash(body), try string(expected, "body_sha256"), "\(c.name) body hash")
            let want = try XCTUnwrap(actBase64urlDecode(try string(expected, "bytes_b64")), c.name)
            XCTAssertEqual(String(decoding: bytes, as: UTF8.self), String(decoding: want, as: UTF8.self),
                           "\(c.name) canonical text")
            XCTAssertEqual(bytes, want, "\(c.name) bytes")
        }
    }

    func testTheFlagsAreSignedAsTwoDigitsAndAnAbsentFlagIsOn() throws {
        func flags(_ f: PerriQueueFlags) -> String {
            let text = String(decoding: ActProof.perriQueueBody(op: .deferPR, repo: repo, number: 1, until: nil,
                                                                flags: f, reason: "r", deferredTo: nil), as: UTF8.self)
            return text.components(separatedBy: "\n")[4]
        }

        XCTAssertEqual(flags(PerriQueueFlags()), "11")
        XCTAssertEqual(flags(PerriQueueFlags(resurfaceOnNewHead: false)), "01")
        XCTAssertEqual(flags(PerriQueueFlags(untilHeadChanges: false)), "10")
        XCTAssertEqual(flags(PerriQueueFlags(resurfaceOnNewHead: false, untilHeadChanges: false)), "00")
        XCTAssertEqual(flags(PerriQueueFlags(resurfaceOnNewHead: true, untilHeadChanges: true)), "11")
    }

    func testAbsentDateReasonAndPersonAreSignedAsADashAndTheEmptyDigest() throws {
        let unhide = try XCTUnwrap(cases.first { $0.name == "unhide" })
        let lines = String(decoding: signedBody(unhide), as: UTF8.self).components(separatedBy: "\n")
        let empty = ActProof.bodyHash(Data())

        XCTAssertEqual(lines, ["unhide", repo, "102", "-", "11", empty, empty])
    }

    func testTheReasonAndThePersonAreSignedAsDigestsNotAsText() throws {
        let deferral = try XCTUnwrap(cases.first { $0.name == "defer" })
        let text = String(decoding: signedBody(deferral), as: UTF8.self)

        XCTAssertFalse(text.contains("waiting on the schema review"))
        XCTAssertFalse(text.contains("dave"))
        XCTAssertTrue(text.contains(ActProof.bodyHash(Data("waiting on the schema review".utf8))))
        XCTAssertTrue(text.contains(ActProof.bodyHash(Data("dave".utf8))))
    }

    // MARK: - The frame

    func testTheFrameOfEachVerbIsTheDaemonsGoldenFrame() throws {
        let golden = try fixtureObject("client-device-act-perri-queue.json")
        XCTAssertEqual(Set(golden.keys), Set(cases.map(\.name)))

        for c in cases {
            let expected = try XCTUnwrap(golden[c.name] as? [String: Any], c.name)
            let proof = try XCTUnwrap(expected["proof"] as? [String: Any])
            let frame = ClientDeviceActPerriQueue(
                host: "studio", op: c.op, repo: repo, number: number, reason: c.reason, deferredTo: c.deferredTo,
                until: c.until, resurfaceOnNewHead: c.flags.resurfaceOnNewHead,
                untilHeadChanges: c.flags.untilHeadChanges,
                proof: ActProofWire(actionId: try XCTUnwrap(proof["action_id"] as? String),
                                    createdAtMs: try XCTUnwrap((proof["created_at_ms"] as? NSNumber)?.uint64Value),
                                    sig: try XCTUnwrap(proof["sig"] as? String)))

            let encoded = try frameObject(frame)

            XCTAssertTrue(equal(encoded, expected), "\(c.name): \(encoded) != \(expected)")
        }
    }

    func testAFrameLeavesOutWhatWasNotSet() throws {
        let hold = try XCTUnwrap(cases.first { $0.name == "hold" })
        let frame = ClientDeviceActPerriQueue(
            host: "studio", op: hold.op, repo: repo, number: number, reason: hold.reason, deferredTo: nil,
            until: nil, resurfaceOnNewHead: nil, untilHeadChanges: nil,
            proof: ActProofWire(actionId: "a", createdAtMs: 1, sig: "s"))

        let keys = Set(try frameObject(frame).keys)

        XCTAssertEqual(keys, ["type", "host", "op", "repo", "number", "reason", "proof"])
    }

    // MARK: - Signing on the device

    private func signed(_ c: Case, rig: ActRig) throws -> ActEnvelope {
        try rig.client.signPerriQueue(host: "studio", op: c.op, repo: repo, number: number, reason: c.reason,
                                      deferredTo: c.deferredTo, until: c.until, flags: c.flags,
                                      signer: rig.ownSigner)
    }

    func testASignedQueueChangeVerifiesUnderTheDevicesKeyOverTheGoldenShapedBytes() throws {
        let rig = ActRig()
        let golden = try fixtureObject("client-device-act-perri-queue.json")

        for c in cases {
            rig.transport.clearSent()
            let envelope = try signed(c, rig: rig)
            XCTAssertNil(rig.client.transmit(envelope), "\(c.name): a queue change needs no unlocked Act session")

            let frame = try XCTUnwrap(rig.transport.sends("device_act_perri_queue").first, c.name)
            XCTAssertEqual(envelope.kind, .perriQueue)
            XCTAssertEqual(envelope.host, "studio")
            XCTAssertEqual(envelope.tag, "perri")
            XCTAssertTrue(actIsLowercaseUUIDv4(envelope.actionId), c.name)

            // Everything but the proof is the golden frame.
            let expected = try XCTUnwrap(golden[c.name] as? [String: Any], c.name)
            XCTAssertTrue(equal(withoutProof(frame), withoutProof(expected)),
                          "\(c.name): \(withoutProof(frame)) != \(withoutProof(expected))")

            // And the signature covers the bytes the daemon rebuilds from it.
            let proof = try XCTUnwrap(frame["proof"] as? [String: Any])
            let actionId = try XCTUnwrap(proof["action_id"] as? String)
            let createdAtMs = try XCTUnwrap((proof["created_at_ms"] as? NSNumber)?.uint64Value)
            let sig = try XCTUnwrap(proof["sig"] as? String)
            XCTAssertEqual(actionId, envelope.actionId, c.name)
            let bytes = try ActProof.actionBytes(kind: .perriQueue, deviceId: rig.credential.deviceId, host: "studio",
                                                 tag: "perri", actionId: actionId, createdAtMs: createdAtMs,
                                                 body: signedBody(c))
            XCTAssertTrue(actVerifies(signature: sig, over: bytes, publicKeyX963: rig.publicKeyX963),
                          "\(c.name): the signature verifies over the perri_queue bytes")
        }
    }

    func testASignatureDoesNotVerifyOverADifferentNoteOrADifferentVerb() throws {
        let rig = ActRig()
        let deferral = try XCTUnwrap(cases.first { $0.name == "defer" })
        rig.client.transmit(try signed(deferral, rig: rig))
        let frame = try XCTUnwrap(rig.transport.sends("device_act_perri_queue").first)
        let proof = try XCTUnwrap(frame["proof"] as? [String: Any])
        let actionId = try XCTUnwrap(proof["action_id"] as? String)
        let createdAtMs = try XCTUnwrap((proof["created_at_ms"] as? NSNumber)?.uint64Value)
        let sig = try XCTUnwrap(proof["sig"] as? String)

        func verifies(op: PerriQueueVerb, reason: String?) throws -> Bool {
            let altered = ActProof.perriQueueBody(op: op, repo: repo, number: number, until: deferral.until,
                                                  flags: deferral.flags, reason: reason, deferredTo: deferral.deferredTo)
            let bytes = try ActProof.actionBytes(kind: .perriQueue, deviceId: rig.credential.deviceId, host: "studio",
                                                 tag: "perri", actionId: actionId, createdAtMs: createdAtMs, body: altered)
            return actVerifies(signature: sig, over: bytes, publicKeyX963: rig.publicKeyX963)
        }

        XCTAssertTrue(try verifies(op: .deferPR, reason: deferral.reason))
        XCTAssertFalse(try verifies(op: .deferPR, reason: "a different note"))
        XCTAssertFalse(try verifies(op: .hold, reason: deferral.reason))
    }

    func testAQueueChangeIsNotSentWhileTheLinkIsDown() async throws {
        let rig = ActRig(connected: false)
        let hold = try XCTUnwrap(cases.first { $0.name == "hold" })

        let refusal = rig.client.transmit(try signed(hold, rig: rig))

        XCTAssertEqual(refusal, .disconnected)
        XCTAssertTrue(rig.transport.sends("device_act_perri_queue").isEmpty)
    }

    func testAQueueChangeIsNotSentToAPrimaryThatDoesNotServeAct() async throws {
        let rig = ActRig(features: [])
        let hold = try XCTUnwrap(cases.first { $0.name == "hold" })

        let refusal = rig.client.transmit(try signed(hold, rig: rig))

        XCTAssertEqual(refusal, .noActFeature)
        XCTAssertTrue(rig.transport.sends("device_act_perri_queue").isEmpty)
    }

    func testThePrimaryServesQueueChangesOnlyWhenItListsTheFeature() async throws {
        XCTAssertTrue(ActRig(features: ["act", "act_perri_queue_v1"]).client.primaryServesPerriQueue)
        XCTAssertFalse(ActRig(features: ["act"]).client.primaryServesPerriQueue)
        XCTAssertFalse(ActRig(features: []).client.primaryServesPerriQueue)
    }

    // MARK: - The socket

    func testTheQueueVerbIsOneTheWebSocketMayCarry() {
        XCTAssertTrue(OutboundPolicy.allows(type: "device_act_perri_queue"))
        XCTAssertTrue(OutboundPolicy.actDeviceTypes.contains("device_act_perri_queue"))
        XCTAssertFalse(OutboundPolicy.allowedTypes.contains("device_act_perri_queue"),
                       "it is a paired device's verb, not a network verb")
        XCTAssertFalse(OutboundPolicy.allows(type: "perri_queue_act"), "the Mac's own unsigned verb stays refused")
    }
}
