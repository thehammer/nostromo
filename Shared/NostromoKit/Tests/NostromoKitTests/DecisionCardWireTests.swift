// NostromoKit — DecisionCardWireTests.swift
//
// The decision card's wire, byte for byte against the daemon's fixtures (`tests/fixtures/act/`):
//   * the card digest vectors, over what the card DREW, including a sub-second deadline that a
//     floating-point `* 1000` truncates (1 ms off, every such decision `request_changed`);
//   * the signed bytes of a decide, for a choice and for Dismiss, and the frames sent;
//   * every new server field (`you_may_answer`, `stays_on_host`, `by_device`, the result states) decodes,
//     leniently: an unknown or mistyped word costs the feature, never the frame.

import XCTest
@testable import NostromoKit

final class DecisionCardWireTests: XCTestCase {

    private func fixtureData(_ file: String, from filePath: String = #filePath) throws -> Data {
        var url = URL(fileURLWithPath: filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        url = url.appendingPathComponent("tests/fixtures/act", isDirectory: true).appendingPathComponent(file)
        guard FileManager.default.fileExists(atPath: url.path) else {
            XCTFail("fixture not found at \(url.path)")
            throw ActFixtureError.missing
        }
        return try Data(contentsOf: url)
    }

    private func fixtureObject(_ file: String) throws -> [String: Any] { try actJSONObject(try fixtureData(file)) }

    private func decode(_ object: [String: Any]) throws -> ServerMsg {
        ServerMsg.decodeHosted(from: try JSONSerialization.data(withJSONObject: object)).msg
    }

    private func decodeText(_ text: String) -> ServerMsg { ServerMsg.decodeHosted(from: Data(text.utf8)).msg }

    // MARK: - The digest

    private static let vectors = [
        "decision-card-digest-basic.json",
        "decision-card-digest-detail-and-choice-detail.json",
        "decision-card-digest-unicode.json",
        "decision-card-digest-combining-marks.json",
        "decision-card-digest-no-deadline.json",
        "decision-card-digest-subsecond-deadline.json",
    ]

    func testEveryDigestVectorMatchesBytesAndDigest() throws {
        for name in Self.vectors {
            let vector = try fixtureObject(name)
            let choices = try (vector["choices"] as? [[String: Any]] ?? []).map {
                try JSONDecoder().decode(DecisionChoice.self, from: JSONSerialization.data(withJSONObject: $0))
            }
            let deadline = (vector["deadline_ms"] as? NSNumber)?.uint64Value
            let bytes = DecisionCardDigest.bytes(requestId: try XCTUnwrap(vector["request_id"] as? String),
                                                 deadlineMs: deadline,
                                                 prompt: try XCTUnwrap(vector["prompt"] as? String),
                                                 detail: vector["detail"] as? String, choices: choices)
            XCTAssertEqual(bytes, actBase64urlDecode(try XCTUnwrap(vector["bytes_b64"] as? String)), name)
            XCTAssertEqual(DecisionCardDigest.digest(of: bytes), vector["digest"] as? String, name)
        }
    }

    func testTheCombiningMarksVectorCountsUTF8BytesNotCharacters() throws {
        let vector = try fixtureObject("decision-card-digest-combining-marks.json")
        let prompt = try XCTUnwrap(vector["prompt"] as? String)
        // The point of the vector: the byte length the digest writes is not Swift's `count`.
        XCTAssertNotEqual(prompt.utf8.count, prompt.count)
        XCTAssertTrue(prompt.unicodeScalars.contains("\u{0301}"))
        XCTAssertTrue(prompt.unicodeScalars.contains("\u{FE0F}"))
        let detail = try XCTUnwrap(vector["detail"] as? String)
        XCTAssertEqual(detail.count, 1)
        XCTAssertEqual(detail.utf8.count, 3)
    }

    // MARK: - The deadline from the wire to the digest

    /// The sub-second vector as a frame: a primary's own, or relayed from a satellite (it names its host).
    private func subSecondFrame(host: String?) throws -> (data: Data, vector: [String: Any]) {
        let vector = try fixtureObject("decision-card-digest-subsecond-deadline.json")
        var frame: [String: Any] = [
            "type": "decision_request", "tag": "cody-1",
            "request_id": try XCTUnwrap(vector["request_id"]),
            "prompt": try XCTUnwrap(vector["prompt"]),
            "choices": try XCTUnwrap(vector["choices"]),
            "deadline": try XCTUnwrap(vector["deadline"] as? String),
            "you_may_answer": true,
        ]
        if let host { frame["host"] = host }
        return (try JSONSerialization.data(withJSONObject: frame), vector)
    }

    private func assertCardHasVectorsDigest(_ data: Data, _ vector: [String: Any], host: String?, line: UInt = #line) throws {
        let hosted = ServerMsg.decodeHosted(from: data)
        XCTAssertEqual(hosted.host, host, line: line)
        guard case .decisionRequest(let tag, let requestId, let prompt, let detail, let choices, _, let deadline, _, _) = hosted.msg
        else { return XCTFail("not a decision request", line: line) }
        XCTAssertEqual(deadline, (vector["deadline_ms"] as? NSNumber)?.uint64Value,
                       "the frame's deadline string reads to the vector's milliseconds", line: line)
        let card = DecisionCard(host: host ?? "studio", tag: tag, requestId: requestId, prompt: prompt, detail: detail,
                                choices: choices, deadlineMs: deadline, youMayAnswer: true)
        let model = DecisionCardModel(card: card, agent: nil, deviceName: "d", canSendAnswers: true, progress: nil,
                                      ending: nil, confirming: nil, nowMs: 0)
        XCTAssertEqual(model.localDigest, vector["digest"] as? String, "the card built from the frame hashes to the vector's digest",
                       line: line)
    }

    func testAPrimarysDecisionRequestFrameCarriesTheSubSecondDeadlineToTheDigest() throws {
        let (data, vector) = try subSecondFrame(host: nil)
        try assertCardHasVectorsDigest(data, vector, host: nil)
    }

    func testASatelliteRelayedDecisionRequestFrameCarriesTheSubSecondDeadlineToTheDigest() throws {
        let (data, vector) = try subSecondFrame(host: "studio")
        try assertCardHasVectorsDigest(data, vector, host: "studio")
    }

    @MainActor
    func testTheSubSecondDeadlineSurvivesTheStoreOnBothPathsAndHashesToTheVectorsDigest() async throws {
        let transport = ActFakeTransport()
        let suite = "DecisionCardWireTests-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }
        let store = DaemonStore(client: transport, cache: nil, chatCache: nil, scopeDefaults: defaults)
        for host in [nil, "studio"] as [String?] {
            let (data, vector) = try subSecondFrame(host: host)
            transport.frames.send(ServerMsg.decodeHosted(from: data))
            await actPump()
            let requestId = try XCTUnwrap(vector["request_id"] as? String)
            let card = try XCTUnwrap(store.decisionCard(host: host, requestId: requestId))
            XCTAssertEqual(card.deadlineMs, (vector["deadline_ms"] as? NSNumber)?.uint64Value, "host \(host ?? "primary")")
            XCTAssertEqual(DecisionCardDigest.digest(requestId: card.requestId, deadlineMs: card.deadlineMs,
                                                     prompt: card.prompt, detail: card.detail, choices: card.choices),
                           vector["digest"] as? String, "host \(host ?? "primary")")
        }
    }

    func testTheSubSecondVectorsWireStringReadsToItsMilliseconds() throws {
        let vector = try fixtureObject("decision-card-digest-subsecond-deadline.json")
        let text = try XCTUnwrap(vector["deadline"] as? String)
        let expected = try XCTUnwrap((vector["deadline_ms"] as? NSNumber)?.uint64Value)

        XCTAssertEqual(DecisionCardDigest.deadlineMs(fromWire: text), expected)
        // The trap the vector exists for: a `Date` keeps seconds since 2001, and `* 1000` truncated gives 1 ms less.
        let viaDate = UInt64(((Double(expected) - 978_307_200_000) / 1000 + 978_307_200) * 1000)
        XCTAssertNotEqual(viaDate, expected, "the vector is one a truncating reader gets wrong")
    }

    func testTheModelsDigestForEachVectorIsTheVectorsDigest() throws {
        for name in Self.vectors {
            let vector = try fixtureObject(name)
            let choices = try (vector["choices"] as? [[String: Any]] ?? []).map {
                try JSONDecoder().decode(DecisionChoice.self, from: JSONSerialization.data(withJSONObject: $0))
            }
            let card = DecisionCard(host: "studio", tag: "cody-1",
                                    requestId: try XCTUnwrap(vector["request_id"] as? String),
                                    prompt: try XCTUnwrap(vector["prompt"] as? String),
                                    detail: vector["detail"] as? String, choices: choices,
                                    deadlineMs: (vector["deadline_ms"] as? NSNumber)?.uint64Value,
                                    youMayAnswer: true)
            let model = DecisionCardModel(card: card, agent: nil, deviceName: "Sample iPhone", canSendAnswers: true,
                                          progress: nil, ending: nil, confirming: nil, nowMs: 0)
            XCTAssertEqual(model.localDigest, vector["digest"] as? String, name)
        }
    }

    func testDeadlineStringsAreReadFromTheirDigits() {
        XCTAssertEqual(DecisionCardDigest.deadlineMs(fromWire: "2024-12-05T12:15:00Z"), 1_733_400_900_000)
        XCTAssertEqual(DecisionCardDigest.deadlineMs(fromWire: "2024-12-05T12:15:00.035Z"), 1_733_400_900_035)
        XCTAssertEqual(DecisionCardDigest.deadlineMs(fromWire: "2024-12-05T12:15:00.5Z"), 1_733_400_900_500)
        XCTAssertEqual(DecisionCardDigest.deadlineMs(fromWire: "2024-12-05T12:15:00.123456789Z"), 1_733_400_900_123)
        XCTAssertEqual(DecisionCardDigest.deadlineMs(fromWire: "1970-01-01T00:00:00.001Z"), 1)
        XCTAssertEqual(DecisionCardDigest.deadlineMs(fromWire: "2024-02-29T23:59:59.999Z"), 1_709_251_199_999)
        for bad in ["soon", "", "2024-12-05T12:15:00", "2024-12-05 12:15:00Z", "2024-13-05T12:15:00Z",
                    "2024-12-05T12:15:00.Z", "2024-12-05T12:15:00.1x3Z", "2024-12-05T12:15:00+01:00"] {
            XCTAssertNil(DecisionCardDigest.deadlineMs(fromWire: bad), bad)
        }
    }

    // MARK: - Signed bytes and frames

    func testTheSignedBytesAreTheDaemonsGoldenBytes() throws {
        let golden = try fixtureObject("decide-signed-bytes.json")
        func string(_ key: String) throws -> String { try XCTUnwrap(golden[key] as? String, key) }

        let body = ActProof.decideBody(requestId: try string("request_id"), cardDigest: try string("card_digest"),
                                       answer: .choice("yes"))
        let bytes = try ActProof.actionBytes(
            kind: .decide, deviceId: try string("device_id"), host: try string("host"), tag: try string("tag"),
            actionId: try string("action_id"),
            createdAtMs: try XCTUnwrap((golden["created_at_ms"] as? NSNumber)?.uint64Value), body: body)

        XCTAssertEqual(String(decoding: body, as: UTF8.self), try string("body"))
        XCTAssertEqual(ActProof.bodyHash(body), try string("body_sha256"))
        XCTAssertEqual(bytes, actBase64urlDecode(try string("bytes_b64")))
        XCTAssertEqual(ActKind.decide.rawValue, try string("kind"))
        let dismiss = ActProof.decideBody(requestId: try string("request_id"), cardDigest: try string("card_digest"),
                                          answer: .dismiss)
        XCTAssertEqual(String(decoding: dismiss, as: UTF8.self), try string("dismiss_body"))
    }

    func testTheDecideFramesAreWhatTheGoldenFramesSay() throws {
        for (file, answer) in [("client-device-act-decide.json", DeviceDecideAnswer.choice("yes")),
                               ("client-device-act-decide-dismiss.json", .dismiss)] {
            let golden = try fixtureObject(file)
            let proof = try XCTUnwrap(golden["proof"] as? [String: Any])
            let frame = ClientDeviceActDecide(
                host: "studio", tag: "cody-1", requestId: "7b2f5f3e-3a58-4c1e-9e53-0f6c1d2a9b11",
                cardDigest: "toh7hc_iOZEiQpF9fJFO4Via7yJalIouSnVXPUGSb9E", answer: answer,
                proof: ActProofWire(actionId: try XCTUnwrap(proof["action_id"] as? String),
                                    createdAtMs: try XCTUnwrap((proof["created_at_ms"] as? NSNumber)?.uint64Value),
                                    sig: try XCTUnwrap(proof["sig"] as? String)))
            let encoded = try actJSONObject(try JSONEncoder().encode(frame))
            XCTAssertTrue(NSDictionary(dictionary: encoded).isEqual(to: golden), "\(file): \(encoded) != \(golden)")
        }
    }

    func testDecideIsAnActVerbTheWebSocketMayCarry() {
        XCTAssertTrue(OutboundPolicy.allows(type: "device_act_decide"))
    }

    // MARK: - Server frames

    func testTheRequestFixturesDecodeWithTheirFacts() throws {
        let facts = try fixtureObject("server-decision-request-device-facts.json")
        let mine = try fixtureObject("server-decision-request-you-may-answer.json")

        func request(_ object: Any?, _ name: String) throws
            -> (deadlineMs: UInt64?, youMayAnswer: Bool, staysOnHost: DecisionStaysOnHost?) {
            guard case .decisionRequest(_, _, _, _, _, _, let deadline, let mayAnswer, let stays) =
                    try decode(try XCTUnwrap(object as? [String: Any], name)) else {
                XCTFail("\(name) did not decode as a decision request")
                return (nil, false, nil)
            }
            return (deadline, mayAnswer, stays)
        }

        XCTAssertEqual(try request(mine["own_session"], "own").youMayAnswer, true)
        XCTAssertEqual(try request(mine["own_session"], "own").deadlineMs, 1_733_400_900_000)
        XCTAssertEqual(try request(mine["satellite_session"], "satellite").youMayAnswer, true)
        XCTAssertEqual(try request(mine["may_not_answer"], "may_not").youMayAnswer, false)
        XCTAssertEqual(try request(mine["stays_on_host"], "stays").staysOnHost, DecisionStaysOnHost.tooLong)
        XCTAssertEqual(try request(facts["stays_too_many_choices"], "many").staysOnHost, .tooManyChoices)
        XCTAssertEqual(try request(facts["stays_hidden_characters"], "hidden").staysOnHost, .hiddenCharacters)
        XCTAssertEqual(try request(facts["stays_too_long"], "long").staysOnHost, .tooLong)
        XCTAssertNil(try request(facts["plain"], "plain").staysOnHost)
        XCTAssertEqual(try request(facts["plain"], "plain").youMayAnswer, false)
        XCTAssertEqual(try request(facts["you_may_answer"], "you_may_answer").youMayAnswer, true)
    }

    func testANewerDaemonsWordsCostTheFeatureNotTheFrame() {
        let base = #"{"type":"decision_request","tag":"t","request_id":"r","prompt":"p","choices":[{"id":"a","label":"A"}]"#
        func parts(_ extra: String) -> (UInt64?, Bool, DecisionStaysOnHost?)? {
            guard case .decisionRequest(_, _, _, _, _, _, let d, let y, let s) = decodeText(base + extra + "}") else { return nil }
            return (d, y, s)
        }

        XCTAssertEqual(parts(#","stays_on_host":"from_the_future""#)?.2, DecisionStaysOnHost.unknown)
        XCTAssertEqual(parts(#","stays_on_host":7"#)?.2, DecisionStaysOnHost.unknown)
        XCTAssertEqual(parts(#","you_may_answer":"yes""#)?.1, false)
        // A deadline that is present and unreadable: nothing can be hashed, so it cannot be answered here.
        XCTAssertEqual(parts(#","deadline":"soon""#)?.2, DecisionStaysOnHost.unknown)
        XCTAssertNil(parts(#","deadline":"soon""#)?.0)
        XCTAssertNil(parts("")?.0)
        XCTAssertNil(parts("")?.2)
    }

    func testResolvedFramesCarryTheDeviceThatAnswered() throws {
        let frames = try XCTUnwrap(try JSONSerialization.jsonObject(
            with: try fixtureData("server-decision-resolved-by-device.json")) as? [[String: Any]])
        var devices: [String?] = []
        for frame in frames {
            guard case .decisionResolved(_, _, _, _, let by) = try decode(frame) else { return XCTFail("not resolved") }
            devices.append(by)
        }
        XCTAssertEqual(devices, ["Sample iPhone", "Sample iPad", nil, nil])
        guard case .decisionResolved(_, _, _, _, let mistyped) =
                decodeText(#"{"type":"decision_resolved","tag":"t","request_id":"r","resolution":"answered","by_device":5}"#)
        else { return XCTFail("a mistyped by_device lost the frame") }
        XCTAssertNil(mistyped)
    }

    func testEveryDecideResultGoldenDecodesToItsStateAndReason() throws {
        let golden = try fixtureObject("server-device-act-result-decide.json")
        let expected: [String: (ActResultState, ActRefusalReason?, String?, String?)] = [
            "answered": (.answered, nil, "Sample iPhone", "yes"),
            "answered_dismiss": (.answered, nil, "Sample iPhone", nil),
            "answered_elsewhere_by_a_device": (.answeredElsewhere, nil, "Sample iPad", "yes"),
            "answered_elsewhere_by_the_mac": (.answeredElsewhere, nil, "studio", "no"),
            "clock_skew": (.refused, .clockSkew, nil, nil),
            "decisions_off": (.refused, .decisionsOff, nil, nil),
            "focus_closed": (.refused, .focusClosed, nil, nil),
            "malformed": (.refused, .malformed, nil, nil),
            "not_answerable": (.refused, .notAnswerable, nil, nil),
            "not_pending": (.refused, .notPending, nil, nil),
            "request_changed": (.refused, .requestChanged, nil, nil),
            "timed_out": (.refused, .timedOut, nil, nil),
        ]
        XCTAssertEqual(Set(golden.keys), Set(expected.keys))
        for (name, want) in expected {
            guard case .deviceActResult(let result) = try decode(try XCTUnwrap(golden[name] as? [String: Any])) else {
                XCTFail("\(name) did not decode as a result"); continue
            }
            XCTAssertEqual(result.state, want.0, name)
            XCTAssertEqual(result.reason, want.1, name)
            XCTAssertEqual(result.by, want.2, name)
            XCTAssertEqual(result.choice, want.3, name)
        }
    }

    func testTheWelcomeNamesThePrimaryForASignedDecision() {
        func host(_ text: String) -> String? { ServerMsg.welcomeHost(from: Data(text.utf8)) }
        XCTAssertEqual(host(#"{"type":"welcome","protocol_version":3,"daemon_pid":1,"host":"sample-mac"}"#), "sample-mac")
        XCTAssertNil(host(#"{"type":"welcome","protocol_version":3,"daemon_pid":1}"#))
        XCTAssertNil(host(#"{"type":"welcome","host":""}"#))
        XCTAssertNil(host(#"{"type":"pong","host":"sample-mac"}"#))
    }
}
