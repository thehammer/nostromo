// NostromoKit — NewSessionWireTests.swift
//
// "New sessions from devices", the wire (`docs/new-session-from-devices.md`), against the daemon's goldens in
// `tests/fixtures/act/`. What these guard:
//   * the choices and the card decode with what the daemon wrote, and a newer daemon's word costs a
//     feature, never the frame;
//   * the two frames the phone sends are the daemon's, field for field, with "left alone" sent as null;
//   * the signed bytes of a create match the daemon's golden vector for every combination of project,
//     model, effort and label.

import XCTest
@testable import NostromoKit

final class NewSessionWireTests: XCTestCase {

    // MARK: - Helpers

    private func fixtureData(_ name: String, from filePath: String = #filePath) throws -> Data {
        var url = URL(fileURLWithPath: filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        url = url.appendingPathComponent("tests/fixtures/act/\(name).json")
        guard FileManager.default.fileExists(atPath: url.path) else {
            XCTFail("fixture not found at \(url.path)")
            throw ActFixtureError.missing
        }
        return try Data(contentsOf: url)
    }

    private func fixture(_ name: String) throws -> [String: Any] { try actJSONObject(try fixtureData(name)) }

    private func decode(_ object: [String: Any]) throws -> HostedServerMsg {
        ServerMsg.decodeHosted(from: try JSONSerialization.data(withJSONObject: object))
    }

    private func encoded<T: Encodable>(_ value: T) throws -> [String: Any] {
        try actJSONObject(try JSONEncoder().encode(value))
    }

    private func options(_ object: [String: Any]) throws -> NewSessionOptionsWire {
        guard case let .newSessionOptions(wire) = try decode(object).msg else {
            XCTFail("not new_session_options: \(object)")
            throw ActFixtureError.missing
        }
        return wire
    }

    private func card(_ object: [String: Any]) throws -> DeviceSessionsCardWire {
        guard case let .deviceSessionsCard(wire) = try decode(object).msg else {
            XCTFail("not a device_sessions_card: \(object)")
            throw ActFixtureError.missing
        }
        return wire
    }

    // MARK: - What the daemon sends

    func testTheChoicesCarryExactlyWhatTheDaemonSent() throws {
        let object = try fixture("server-new-session-options")
        XCTAssertEqual(try decode(object).host, "mac-b")

        let wire = try options(object)

        XCTAssertEqual(wire.host, "mac-b")
        XCTAssertEqual(wire.requestId, "r1")
        XCTAssertEqual(wire.gate, .open)
        XCTAssertEqual(wire.agents, [NewSessionAgentWire(name: "cody", model: "sonnet", effort: "high")])
        XCTAssertEqual(wire.defaultAgent, "cody")
        XCTAssertEqual(wire.models, [ModelFamilyWire(alias: "sonnet", displayName: "Sonnet", resolved: nil,
                                                     efforts: ["low", "high"], rank: 1)])
        XCTAssertEqual(wire.projects, ["blog", "notes-app"])
        XCTAssertFalse(wire.truncated)
    }

    func testAnAgentWithNoStartModelOrEffortDecodesWithNeither() throws {
        var object = try fixture("server-new-session-options")
        object["agents"] = [["name": "claudia"]]
        object["truncated"] = true

        let wire = try options(object)

        XCTAssertEqual(wire.agents, [NewSessionAgentWire(name: "claudia")])
        XCTAssertTrue(wire.truncated)
    }

    func testEachGateWordDecodesAndAnUnknownOneStillDecodesTheFrame() throws {
        let cases: [(String, NewSessionGate)] = [
            ("open", .open), ("switched_off", .switchedOff), ("not_personal", .notPersonal),
            ("not_accepted", .notAccepted), ("moon_phase", .unknown),
        ]
        for (word, gate) in cases {
            var object = try fixture("server-new-session-options")
            object["gate"] = word
            XCTAssertEqual(try options(object).gate, gate, word)
        }
    }

    func testTheCardNamesTheMacWhetherItTakesPartAndItsGate() throws {
        let object = try fixture("server-device-sessions-card")
        XCTAssertEqual(try decode(object).host, "mac-b")

        XCTAssertEqual(try card(object), DeviceSessionsCardWire(host: "mac-b", supported: true, gate: .switchedOff))
    }

    func testAWorkMacsCardIsUnsupportedAndNotPersonal() throws {
        var object = try fixture("server-device-sessions-card")
        object["supported"] = false
        object["gate"] = "not_personal"

        XCTAssertEqual(try card(object), DeviceSessionsCardWire(host: "mac-b", supported: false, gate: .notPersonal))
    }

    func testASessionStartedResultCarriesTheNewSessionsTag() throws {
        let frame = ServerMsg.decodeHosted(from: try fixtureData("server-device-act-result-session"))
        guard case let .deviceActResult(wire) = frame.msg else { return XCTFail("not a result: \(frame.msg)") }

        XCTAssertEqual(wire.state, .sessionStarted)
        XCTAssertEqual(wire.tag, "cody-1a2b3c4d")
        XCTAssertEqual(wire.actionId, "9b1f6c52-8d14-4a70-b3ce-2f90a7d5e461")
        XCTAssertEqual(wire.host, "mac-b")
        XCTAssertNil(wire.reason)
    }

    func testTheThreeNewRefusalsAreKnownAndNotTheUnknownOne() throws {
        let cases: [(String, ActRefusalReason)] = [
            ("sessions_off", .sessionsOff), ("choices_changed", .choicesChanged), ("start_failed", .startFailed),
        ]
        for (word, reason) in cases {
            var object = try fixture("server-device-act-result-session")
            object["state"] = "refused"
            object["reason"] = word
            object["tag"] = nil
            guard case let .deviceActResult(wire) = try decode(object).msg else { return XCTFail(word) }
            XCTAssertEqual(wire.state, .refused, word)
            XCTAssertEqual(wire.reason, reason, word)
            XCTAssertNil(wire.tag, word)
        }
    }

    // MARK: - What the phone sends

    func testTheReadOfTheChoicesNamesTheMacAndTheRequestAndNothingElse() throws {
        let sent = try encoded(ClientNewSessionOptionsGet(host: "mac-b", requestId: "r1"))

        XCTAssertEqual(NSDictionary(dictionary: sent),
                       ["type": "new_session_options_get", "host": "mac-b", "request_id": "r1"] as NSDictionary)
    }

    func testTheCreateThePhoneEncodesIsTheDaemonsFixtureWithWhatWasLeftAloneSentAsNull() throws {
        let golden = try fixture("client-device-act-session-create")
        let proof = try XCTUnwrap(golden["proof"] as? [String: Any])
        let message = ClientDeviceActSessionCreate(
            host: "mac-b", agent: "cody", project: nil, model: "sonnet", effort: nil, label: "Café notes",
            proof: ActProofWire(actionId: try XCTUnwrap(proof["action_id"] as? String),
                                createdAtMs: 1_795_000_000_000,
                                sig: try XCTUnwrap(proof["sig"] as? String)))

        XCTAssertEqual(NSDictionary(dictionary: try encoded(message)), NSDictionary(dictionary: golden))
    }

    func testEveryAbsentOptionIsPresentAsNullNotLeftOut() throws {
        let message = ClientDeviceActSessionCreate(
            host: "mac-b", agent: "cody", project: nil, model: nil, effort: nil, label: nil,
            proof: ActProofWire(actionId: "a", createdAtMs: 1, sig: "s"))

        let sent = try encoded(message)

        for key in ["project", "model", "effort", "label"] {
            XCTAssertTrue(sent[key] is NSNull, "\(key) is sent as null: \(sent)")
        }
    }

    // MARK: - The signed bytes

    func testTheCreateIsSignedAsSessionCreateForTheConstantTag() {
        XCTAssertEqual(ActKind.sessionCreate.rawValue, "session_create")
        XCTAssertEqual(ActProof.newSessionTag, "new_session")
    }

    func testTheSignedBytesMatchTheDaemonsVectorForEveryCombination() throws {
        let golden = try fixture("session-create-signed-bytes")
        let deviceId = try XCTUnwrap(golden["device_id"] as? String)
        let host = try XCTUnwrap(golden["host"] as? String)
        let actionId = try XCTUnwrap(golden["action_id"] as? String)
        let createdAtMs = try XCTUnwrap((golden["created_at_ms"] as? NSNumber)?.uint64Value)
        let vectors = try XCTUnwrap(golden["vectors"] as? [[String: Any]])
        XCTAssertEqual(vectors.count, 16, "project, model, effort and label, each present or absent")

        for vector in vectors {
            let agent = try XCTUnwrap(vector["agent"] as? String)
            let body = ActProof.sessionCreateBody(
                agent: agent, project: vector["project"] as? String, model: vector["model"] as? String,
                effort: vector["effort"] as? String, label: vector["label"] as? String)
            let expectedBody = try XCTUnwrap(vector["body"] as? String)

            XCTAssertEqual(body, Data(expectedBody.utf8), expectedBody)
            let bytes = try ActProof.actionBytes(
                kind: .sessionCreate, deviceId: deviceId, host: host, tag: ActProof.newSessionTag,
                actionId: actionId, createdAtMs: createdAtMs, body: body)
            XCTAssertEqual(bytes, Data(try XCTUnwrap(vector["signed_bytes"] as? String).utf8), expectedBody)
        }
    }

    func testAnAbsentFieldAndAnEmptyOneAreSignedDifferently() {
        let absent = ActProof.sessionCreateBody(agent: "cody", project: nil, model: nil, effort: nil, label: nil)
        let empty = ActProof.sessionCreateBody(agent: "cody", project: "", model: nil, effort: nil, label: nil)

        XCTAssertNotEqual(absent, empty)
    }
}
