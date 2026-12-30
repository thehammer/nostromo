// NostromoKit — PerriAutoScopeDigestTests.swift
//
// Perri's auto mode on the wire, against the daemon's goldens. What a person agrees to is the digest of the
// rules version, so what these guard is:
//   * the digest and its bytes are the daemon's;
//   * every status card and every result of an arm or an off decodes;
//   * the signed bytes of an arm and a keep-on are the daemon's, and what the phone signs carries the digest
//     of the rules IT holds;
//   * the two frames a device sends are the daemon's, key for key.

import XCTest
import CryptoKit
@testable import NostromoKit

@MainActor
final class PerriAutoScopeDigestTests: XCTestCase {

    private typealias Fx = PerriDecisionFixtures

    private func string(_ object: [String: Any], _ key: String) throws -> String {
        try XCTUnwrap(object[key] as? String, key)
    }

    private func createdAt(_ object: [String: Any]) throws -> UInt64 {
        try XCTUnwrap((object["created_at_ms"] as? NSNumber)?.uint64Value)
    }

    private func encodedObject(_ message: some Encodable) throws -> [String: Any] {
        try actJSONObject(try JSONEncoder().encode(message))
    }

    // MARK: - The digest

    func testTheScopeDigestAndItsBytesAreTheDaemons() throws {
        for version in [1, 2] {
            let golden = try Fx.object("perri-auto-scope-digest-v\(version).json")
            let bytes = try XCTUnwrap(Data(base64Encoded: try string(golden, "bytes_b64")))

            XCTAssertEqual(PerriAutoScopeDigest.bytes(rulesVersion: version), bytes, "v\(version)")
            XCTAssertEqual(PerriAutoScopeDigest.digest(rulesVersion: version), try string(golden, "digest"),
                           "v\(version)")
        }
    }

    // MARK: - The status card

    private struct Expected {
        let state: PerriDeviceAutoState
        var trip: PerriDeviceAutoTrip?
        var lapse: PerriDeviceAutoLapse?
        var why: PerriDeviceAutoUnavailable?
        /// What a personal Mac says; a work Mac always says `at_mac_only`.
        var arm: PerriDeviceAutoArm = .allowed
    }

    func testEveryStatusCardOfTheGoldenDecodes() throws {
        let cases: [String: Expected] = [
            "lapsed_identity_changed": Expected(state: .lapsed, lapse: .identityChanged),
            "lapsed_not_reconfirmed": Expected(state: .lapsed, lapse: .notReconfirmed),
            "lapsed_rules_changed": Expected(state: .lapsed, lapse: .rulesChanged),
            "off": Expected(state: .off, arm: .notConfiguredAtMac),
            "off_by_device": Expected(state: .off),
            "on": Expected(state: .on),
            "reconfirm_due": Expected(state: .reconfirmDue),
            "tripped_github_rate_limited": Expected(state: .tripped, trip: .githubRateLimited),
            "tripped_github_refused": Expected(state: .tripped, trip: .githubRefused),
            "tripped_outcome_unknown": Expected(state: .tripped, trip: .outcomeUnknown),
            "tripped_repeated_failures": Expected(state: .tripped, trip: .repeatedFailures),
            "unavailable_no_login": Expected(state: .unavailable, why: .noLogin, arm: .notConfiguredAtMac),
            "unavailable_perri_disabled": Expected(state: .unavailable, why: .perriDisabled, arm: .notConfiguredAtMac),
        ]
        let names = Set(cases.keys.flatMap { ["personal_\($0)", "work_\($0)"] })
        XCTAssertEqual(Set(try PerriAutoFixtures.statuses().keys), names, "every entry is looked at")

        for (suffix, expected) in cases {
            for kind in ["personal", "work"] {
                let name = "\(kind)_\(suffix)"
                let hosted = try PerriAutoFixtures.hosted(try PerriAutoFixtures.frame(name))
                XCTAssertEqual(hosted.host, "mac-b", name)
                let card = try PerriAutoFixtures.card(name)

                XCTAssertEqual(card.state, expected.state, name)
                XCTAssertEqual(card.trip, expected.trip, name)
                XCTAssertEqual(card.lapse, expected.lapse, name)
                XCTAssertEqual(card.whyUnavailable, expected.why, name)
                XCTAssertEqual(card.deviceArm, kind == "work" ? .atMacOnly : expected.arm, name)
                XCTAssertEqual(card.rulesVersion, 1, name)
                XCTAssertEqual(card.scopeDigest, PerriAutoFixtures.digestV1, name)
            }
        }
    }

    func testACardsTimesCountsAndNamesAreRead() throws {
        let card = try PerriAutoFixtures.card("personal_reconfirm_due")

        XCTAssertEqual(card.sinceMin, 1_794_999_960_000)
        XCTAssertEqual(card.confirmedMin, 1_794_999_960_000)
        XCTAssertEqual(card.reconfirmDueMin, 1_795_604_760_000)
        XCTAssertEqual(card.lapsesMin, 1_795_863_960_000)
        XCTAssertEqual(card.lastPostMin, 1_795_003_560_000)
        XCTAssertNil(card.endedMin)
        XCTAssertEqual(card.postsSinceArmed, 3)
        XCTAssertEqual(card.armedBy?.kind, .mac)
        XCTAssertEqual(card.armedBy?.name, "mac-b")
        XCTAssertNil(card.endedBy)

        let off = try PerriAutoFixtures.card("personal_off_by_device")
        XCTAssertEqual(off.endedMin, 1_795_086_360_000)
        XCTAssertEqual(off.endedBy?.kind, .device)
        XCTAssertEqual(off.endedBy?.name, "Sample iPhone")
    }

    func testAWorkMacsCardDecodesWithBothNamesEmpty() throws {
        let card = try PerriAutoFixtures.card("work_off_by_device")

        XCTAssertEqual(card.armedBy?.name, "")
        XCTAssertEqual(card.endedBy?.name, "")
        XCTAssertEqual(card.endedBy?.kind, .device)
    }

    func testAWordThisBuildDoesNotKnowDecodesAsUnknown() throws {
        let card = try PerriAutoFixtures.card("personal_off_by_device") {
            $0["state"] = "warping"
            $0["why_unavailable"] = "sunspots"
            $0["trip"] = "solar_flare"
            $0["lapse"] = "old_age"
            $0["device_arm"] = "by_owl"
            $0["ended_by"] = ["kind": "cat", "name": "Jonesy"]
        }

        XCTAssertEqual(card.state, .unknown)
        XCTAssertEqual(card.whyUnavailable, .unknown)
        XCTAssertEqual(card.trip, .unknown)
        XCTAssertEqual(card.lapse, .unknown)
        XCTAssertEqual(card.deviceArm, .unknown)
        XCTAssertEqual(card.endedBy?.kind, .unknown)
    }

    // MARK: - The results

    func testEveryResultOfTheGoldenDecodes() throws {
        let cases: [String: (state: ActResultState, reason: ActRefusalReason?, choice: String?)] = [
            "auto_unavailable": (.refused, .autoUnavailable, nil),
            "egress_metadata": (.refused, .egressMetadata, nil),
            "kind_not_allowed": (.refused, .kindNotAllowed, nil),
            "not_configured_at_mac": (.refused, .notConfiguredAtMac, nil),
            "not_open": (.refused, .notOpen, nil),
            "scope_changed": (.refused, .scopeChanged, nil),
            "on": (.answered, nil, "on"),
            "reconfirmed": (.answered, nil, "reconfirmed"),
            "off": (.answered, nil, "off"),
            "off_host_unreachable": (.refused, .hostUnreachable, nil),
            "off_kind_not_allowed": (.refused, .kindNotAllowed, nil),
        ]
        let golden = try Fx.object("server-device-act-result-perri-auto.json")
        XCTAssertEqual(Set(golden.keys), Set(cases.keys), "every entry is looked at")

        for (name, expected) in cases {
            let hosted = try PerriAutoFixtures.hosted(try XCTUnwrap(golden[name] as? [String: Any], name))
            guard case .deviceActResult(let result) = hosted.msg else {
                XCTFail("\(name) decoded as \(hosted.msg)")
                continue
            }
            XCTAssertEqual(result.state, expected.state, name)
            XCTAssertEqual(result.reason, expected.reason, name)
            XCTAssertEqual(result.choice, expected.choice, name)
        }
    }

    // MARK: - What is signed

    func testTheSignedBytesOfAnArmAndAKeepOnAreTheDaemons() throws {
        let golden = try Fx.object("perri-auto-signed-bytes.json")
        let key = P256.Signing.PrivateKey()
        for (name, op) in [("arm", PerriAutoOp.arm), ("reconfirm", PerriAutoOp.reconfirm)] {
            let vector = try XCTUnwrap(golden[name] as? [String: Any], name)
            let body = ActProof.perriAutoBody(op: op, scopeDigest: PerriAutoFixtures.digestV1)
            XCTAssertEqual(body, Data(try string(vector, "body").utf8), name)
            XCTAssertEqual(ActProof.bodyHash(body), try string(vector, "body_sha256"), name)
            XCTAssertEqual(ActKind.perriAuto.rawValue, try string(vector, "kind"), name)

            let bytes = try ActProof.actionBytes(
                kind: .perriAuto, deviceId: try string(vector, "device_id"), host: try string(vector, "host"),
                tag: try string(vector, "tag"), actionId: try string(vector, "action_id"),
                createdAtMs: try createdAt(vector), body: body)

            let expected = try XCTUnwrap(actBase64urlDecode(try string(vector, "bytes_b64")), name)
            XCTAssertEqual(bytes, expected, name)
            let signature = ActProof.base64url(try key.signature(for: bytes).derRepresentation)
            XCTAssertTrue(actVerifies(signature: signature, over: expected,
                                      publicKeyX963: key.publicKey.x963Representation), name)
        }
    }

    func testAnArmIsSignedOverTheDigestOfTheRulesThisBuildHolds() throws {
        let rig = ActRig()
        let rules = try XCTUnwrap(PerriAutoRules.rules(for: 1))
        for op in [PerriAutoOp.arm, .reconfirm] {
            let envelope = try rig.client.signPerriAuto(host: "mac-b", op: op, rules: rules, signer: rig.ownSigner)

            XCTAssertEqual(envelope.kind, .perriAuto)
            XCTAssertEqual(envelope.host, "mac-b")
            XCTAssertEqual(envelope.tag, "perri")
            XCTAssertNil(rig.client.transmit(envelope), "it has its own Face ID: no Act session needed")
            let frame = try XCTUnwrap(rig.transport.sends("device_act_perri_auto").last)
            XCTAssertEqual(frame["op"] as? String, op.rawValue)
            XCTAssertEqual(frame["scope_digest"] as? String, PerriAutoFixtures.digestV1)
            let proof = try XCTUnwrap(frame["proof"] as? [String: Any])
            XCTAssertEqual(proof["action_id"] as? String, envelope.actionId)
            let bytes = try ActProof.actionBytes(
                kind: .perriAuto, deviceId: rig.credential.deviceId, host: "mac-b", tag: "perri",
                actionId: envelope.actionId, createdAtMs: envelope.createdAtMs,
                body: ActProof.perriAutoBody(op: op, scopeDigest: PerriAutoFixtures.digestV1))
            XCTAssertTrue(actVerifies(signature: try string(proof, "sig"), over: bytes,
                                      publicKeyX963: rig.publicKeyX963), op.rawValue)
        }
    }

    // MARK: - The frames a device sends

    func testTheArmAndKeepOnFramesAreTheGoldens() throws {
        let golden = try Fx.object("client-device-act-perri-auto.json")
        for (name, op) in [("arm", PerriAutoOp.arm), ("reconfirm", PerriAutoOp.reconfirm)] {
            let frame = try XCTUnwrap(golden[name] as? [String: Any], name)
            let proof = try XCTUnwrap(frame["proof"] as? [String: Any])
            let message = ClientDeviceActPerriAuto(
                host: try string(frame, "host"), op: op, scopeDigest: try string(frame, "scope_digest"),
                proof: ActProofWire(actionId: try string(proof, "action_id"), createdAtMs: try createdAt(proof),
                                    sig: try string(proof, "sig")))

            XCTAssertEqual(try encodedObject(message) as NSDictionary, frame as NSDictionary, name)
        }
    }

    func testTheOffFrameIsTheGoldenAndCarriesNoProof() throws {
        let golden = try Fx.object("client-device-perri-auto-off.json")
        let message = ClientDevicePerriAutoOff(host: try string(golden, "host"),
                                               actionId: try string(golden, "action_id"))

        XCTAssertEqual(try encodedObject(message) as NSDictionary, golden as NSDictionary)
    }

    func testAPairedDeviceMaySendBothVerbs() {
        XCTAssertTrue(OutboundPolicy.actDeviceTypes.contains("device_act_perri_auto"))
        XCTAssertTrue(OutboundPolicy.actDeviceTypes.contains("device_perri_auto_off"))
    }
}
