// NostromoKit — PerriDeviceWireTests.swift
//
// Perri from devices on the wire: what a personal Mac tells the phone (`perri_device_state`, the result
// of a start) and what the phone signs and sends to start a review (`device_act_perri_start`). What
// these guard, against the daemon's goldens (`tests/fixtures/act/`):
//   * the projection decodes with every field, the run and all four decision cards;
//   * a word this build does not know decodes to that enum's `unknown` and the frame survives;
//   * a decision card this build cannot read costs that card, never the frame;
//   * every result the daemon can answer with decodes, with its reason and its `run_id`;
//   * the start frame has exactly the golden's keys (no text field of any kind);
//   * the signed bytes and the body hash are the daemon's, and a signed start verifies under the
//     device's key.

import XCTest
@testable import NostromoKit

@MainActor
final class PerriDeviceWireTests: XCTestCase {

    // MARK: - Helpers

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

    private func decode(_ object: [String: Any]) throws -> HostedServerMsg {
        ServerMsg.decodeHosted(from: try JSONSerialization.data(withJSONObject: object))
    }

    private func projection(_ hosted: HostedServerMsg, file: StaticString = #filePath,
                            line: UInt = #line) throws -> PerriDeviceState {
        guard case .perriDeviceState(let state) = hosted.msg else {
            XCTFail("expected perri_device_state, got \(hosted.msg)", file: file, line: line)
            throw ActFixtureError.missing
        }
        return state
    }

    private func goldenProjection() throws -> PerriDeviceState {
        try projection(ServerMsg.decodeHosted(from: try fixtureData("server-perri-device-state.json")))
    }

    private func goldenObject() throws -> [String: Any] { try fixtureObject("server-perri-device-state.json") }

    private func goldenDecisions() throws -> [[String: Any]] {
        try XCTUnwrap(try goldenObject()["decisions"] as? [[String: Any]])
    }

    // MARK: - The projection golden

    func testTheProjectionGoldenIsFiledUnderTheSatelliteThatSentIt() throws {
        let hosted = ServerMsg.decodeHosted(from: try fixtureData("server-perri-device-state.json"))

        XCTAssertEqual(hosted.host, "mac-b")
        _ = try projection(hosted)
    }

    func testTheProjectionGoldenDecodesTheGateTheCountAndTheRun() throws {
        let state = try goldenProjection()

        XCTAssertEqual(state.gate, .open)
        XCTAssertEqual(state.queueCount, 27)
        XCTAssertEqual(state.updatedAtMs, 1_795_000_000_500)
        let run = try XCTUnwrap(state.run)
        XCTAssertEqual(run.runId, "RunRunRunRunRunRunRun0")
        XCTAssertEqual(run.state, .running)
        XCTAssertNil(run.failure)
        XCTAssertEqual(run.startedBy, PerriDeviceRunStarter(kind: .device, name: "Rivera iPhone"))
        XCTAssertEqual(run.startedAtMs, 1_794_999_000_000)
        XCTAssertEqual(run.updatedAtMs, 1_794_999_900_000)
        XCTAssertNil(run.endedAtMs)
        XCTAssertEqual(run.total, 27)
        XCTAssertEqual(run.reviewed, 6)
        XCTAssertEqual(run.decided, 4)
        XCTAssertEqual(run.leftForHost, 2)
        XCTAssertEqual(run.waiting, 3)
    }

    func testTheProjectionGoldenDecodesTheFirstDecisionCardInFull() throws {
        let card = try XCTUnwrap(try goldenProjection().decisions.first)

        XCTAssertEqual(card.id, "AbCdEfGhIjKlMnOpQrStUv")
        XCTAssertEqual(card.nonce, "n0Nc3-n0Nc3_n0Nc3-n0Nc")
        XCTAssertEqual(card.offeredAtMs, 1_794_999_990_000)
        XCTAssertEqual(card.kind, .single)
        XCTAssertEqual(card.recommendation, .requestChanges)
        XCTAssertEqual(card.prs.count, 1)
        let pr = try XCTUnwrap(card.prs.first)
        XCTAssertEqual(pr.repo, "carefeed/web-app")
        XCTAssertEqual(pr.number, 6463)
        XCTAssertEqual(pr.headSha, String(repeating: "a", count: 40))
        XCTAssertEqual(pr.title, "Retry the export upload")
        XCTAssertEqual(pr.author, "dana-k")
        XCTAssertEqual(pr.changedLines, 418)
        XCTAssertEqual(pr.ci, .success)
        XCTAssertFalse(pr.protected)
        XCTAssertEqual(card.counts.blocking, 2)
        XCTAssertEqual(card.counts.minor, 1)
        XCTAssertEqual(card.counts.nit, 0)
        XCTAssertEqual(card.reasoning, "The retry loop has no backoff, so an outage spins the worker.")
        XCTAssertFalse(card.reasoningWithheld)
        XCTAssertEqual(card.review.event, .requestChanges)
        XCTAssertTrue(card.review.hasText)
        XCTAssertEqual(card.review.commentCount, 2)
        XCTAssertNil(card.review.textWithheld)
        XCTAssertNil(card.batchLabel)
        XCTAssertEqual(card.state, .open)
        XCTAssertNil(card.answered)
        XCTAssertNil(card.autoSkip)
        XCTAssertNil(card.notPosted)
        XCTAssertNil(card.staleReason)
        XCTAssertEqual(card.answers, [.requestChanges, .approve, .leave])
        XCTAssertEqual(card.cardDigest, "cOwp0KDkfQSyam5gzGqVIp7A3orwTt3zaAbX_d3JQSc")
    }

    func testTheProjectionGoldenDecodesTheProtectedTheBatchAndThePostedCards() throws {
        let decisions = try goldenProjection().decisions
        XCTAssertEqual(decisions.count, 4)

        let protected = decisions[1]
        XCTAssertEqual(protected.prs.map(\.number), [912])
        XCTAssertTrue(try XCTUnwrap(protected.prs.first).protected)
        XCTAssertEqual(protected.reasoning, "")
        XCTAssertTrue(protected.reasoningWithheld)
        XCTAssertEqual(protected.review.textWithheld, .protected)
        XCTAssertEqual(protected.answers, [.leave])
        XCTAssertEqual(protected.cardDigest, "ZYa4979UzdTwM8uaxajiUyUvW-D2NO-Jjb0VS7Sgxi0")

        let batch = decisions[2]
        XCTAssertEqual(batch.kind, .batch)
        XCTAssertEqual(batch.recommendation, .approve)
        XCTAssertEqual(batch.batchLabel, .dependencyBumps)
        XCTAssertEqual(batch.prs.map(\.number), [101, 102, 77])
        XCTAssertNil(batch.prs[2].changedLines)
        XCTAssertEqual(batch.prs[2].ci, .pending)
        XCTAssertNil(batch.review.event)
        XCTAssertFalse(batch.review.hasText)
        XCTAssertEqual(batch.answers, [.approve, .leave])
        XCTAssertEqual(batch.cardDigest, "EIUFjkiVaBf6jnJKknw0DP3EzfA4ke0fNdvALo42L9c")

        let posted = decisions[3]
        XCTAssertEqual(posted.id, "ZyXwVuTsRqPoNmLkJiHgFe")
        XCTAssertEqual(posted.state, .posted)
        let answered = try XCTUnwrap(posted.answered)
        XCTAssertEqual(answered.by.kind, .device)
        XCTAssertEqual(answered.by.name, "Rivera iPhone")
        XCTAssertEqual(answered.answer, .requestChanges)
        XCTAssertEqual(answered.atMs, 1_794_995_040_000)
        XCTAssertEqual(posted.answers, [])
        XCTAssertEqual(posted.cardDigest, "lsNeIs3bxyGfgTcxM2F7sr342d4OXZYiNG_rK_uyaQc")
    }

    func testAProjectionWithNoRunAndNoDecisionsDecodes() throws {
        var object = try goldenObject()
        object["run"] = NSNull()
        object.removeValue(forKey: "decisions")

        let state = try projection(try decode(object))

        XCTAssertNil(state.run)
        XCTAssertEqual(state.decisions, [])
        XCTAssertEqual(state.queueCount, 27)
    }

    // MARK: - Words this build does not know

    func testAnUnknownGateOrRunWordDecodesToUnknownAndTheFrameSurvives() throws {
        var object = try goldenObject()
        object["gate"] = "gravity_failed"
        var run = try XCTUnwrap(object["run"] as? [String: Any])
        run["state"] = "warping"
        run["failure"] = "out_of_fuel"
        run["started_by"] = ["kind": "cat", "name": "Jonesy"]
        object["run"] = run

        let state = try projection(try decode(object))

        XCTAssertEqual(state.gate, .unknown)
        XCTAssertEqual(state.run?.state, .unknown)
        XCTAssertEqual(state.run?.failure, .unknown)
        XCTAssertEqual(state.run?.startedBy.kind, .unknown)
        XCTAssertEqual(state.run?.startedBy.name, "Jonesy")
        XCTAssertEqual(state.queueCount, 27)
        XCTAssertEqual(state.decisions.count, 4)
    }

    func testAnUnknownWordInEveryDecisionFieldDecodesToUnknownAndTheCardSurvives() throws {
        var card = try XCTUnwrap(try goldenDecisions().first)
        card["kind"] = "triple"
        card["recommendation"] = "shrug"
        card["batch_label"] = "misc_prs"
        card["state"] = "floating"
        card["auto_skip"] = "mood"
        card["not_posted"] = "solar_flare"
        card["stale_reason"] = "old_age"
        card["answers"] = ["maybe", "leave"]
        card["answered"] = ["by": ["kind": "cat", "name": "Jonesy"], "answer": "maybe", "at_ms": 1] as [String: Any]
        var review = try XCTUnwrap(card["review"] as? [String: Any])
        review["event"] = "shrug"
        review["text_withheld"] = "classified"
        card["review"] = review
        var pr = try XCTUnwrap((card["prs"] as? [[String: Any]])?.first)
        pr["ci"] = "purple"
        card["prs"] = [pr]
        var object = try goldenObject()
        object["decisions"] = [card]

        let decoded = try XCTUnwrap(try projection(try decode(object)).decisions.first)

        XCTAssertEqual(decoded.kind, .unknown)
        XCTAssertEqual(decoded.recommendation, .unknown)
        XCTAssertEqual(decoded.batchLabel, .unknown)
        XCTAssertEqual(decoded.state, .unknown)
        XCTAssertEqual(decoded.autoSkip, .unknown)
        XCTAssertEqual(decoded.notPosted, .unknown)
        XCTAssertEqual(decoded.staleReason, .unknown)
        XCTAssertEqual(decoded.answers, [.unknown, .leave])
        XCTAssertEqual(decoded.answered?.by.kind, .unknown)
        XCTAssertEqual(decoded.answered?.answer, .unknown)
        XCTAssertEqual(decoded.review.event, .unknown)
        XCTAssertEqual(decoded.review.textWithheld, .unknown)
        XCTAssertEqual(decoded.prs.first?.ci, .unknown)
    }

    // MARK: - A card that cannot be read

    func testAnUnreadableCardCostsOnlyThatCard() throws {
        let cards = try goldenDecisions()
        var missingField = cards[1]
        missingField.removeValue(forKey: "card_digest")
        var wrongShape = cards[2]
        wrongShape["prs"] = "not a list"
        let unreadable: [(name: String, value: Any)] = [
            ("a missing field", missingField),
            ("a field of the wrong shape", wrongShape),
            ("not an object", 42),
            ("null", NSNull()),
        ]

        for entry in unreadable {
            var object = try goldenObject()
            object["decisions"] = [cards[0], entry.value, cards[3]]

            let state = try projection(try decode(object))

            XCTAssertEqual(state.decisions.map(\.cardDigest),
                           ["cOwp0KDkfQSyam5gzGqVIp7A3orwTt3zaAbX_d3JQSc",
                            "lsNeIs3bxyGfgTcxM2F7sr342d4OXZYiNG_rK_uyaQc"], entry.name)
            XCTAssertEqual(state.run?.state, .running, entry.name)
            XCTAssertEqual(state.queueCount, 27, entry.name)
        }
    }

    func testAProjectionWithoutAGateIsUnknownRatherThanAnOpenGate() throws {
        var object = try goldenObject()
        object.removeValue(forKey: "gate")

        let hosted = try decode(object)

        XCTAssertTrue(actIsUnknown(hosted.msg))
    }

    // MARK: - Results

    private struct ResultCase {
        let name: String
        let state: ActResultState
        var reason: ActRefusalReason? = nil
        var runId: String? = nil
        var by: String? = nil
        var choice: String? = nil
    }

    private let results: [ResultCase] = [
        ResultCase(name: "answered", state: .answered, by: "Rivera iPhone", choice: "request_changes"),
        ResultCase(name: "answered_elsewhere", state: .answeredElsewhere, by: "mac-b", choice: "approve"),
        ResultCase(name: "clock_skew", state: .refused, reason: .clockSkew),
        ResultCase(name: "decision_changed", state: .refused, reason: .decisionChanged),
        ResultCase(name: "decision_stale", state: .refused, reason: .decisionStale),
        ResultCase(name: "not_accepted", state: .refused, reason: .notAccepted),
        ResultCase(name: "not_answerable", state: .refused, reason: .notAnswerable),
        ResultCase(name: "not_open", state: .refused, reason: .notOpen),
        ResultCase(name: "perri_off", state: .refused, reason: .perriOff),
        ResultCase(name: "perri_unavailable", state: .refused, reason: .perriUnavailable),
        ResultCase(name: "run_in_progress", state: .runInProgress, runId: "RunRunRunRunRunRunRun0"),
        ResultCase(name: "run_started", state: .runStarted, runId: "RunRunRunRunRunRunRun0"),
    ]

    func testEveryResultInTheGoldenDecodesWithItsStateReasonAndRunId() throws {
        let golden = try fixtureObject("server-device-act-result-perri.json")
        XCTAssertEqual(Set(golden.keys), Set(results.map(\.name)), "the golden holds exactly the cases tested here")

        for expected in results {
            let object = try XCTUnwrap(golden[expected.name] as? [String: Any], expected.name)

            let hosted = try decode(object)

            guard case .deviceActResult(let result) = hosted.msg else {
                XCTFail("\(expected.name) decoded as \(hosted.msg)")
                continue
            }
            XCTAssertEqual(result.actionId, object["action_id"] as? String, expected.name)
            XCTAssertEqual(result.host, "mac-b", expected.name)
            XCTAssertEqual(result.state, expected.state, expected.name)
            XCTAssertEqual(result.reason, expected.reason, expected.name)
            XCTAssertEqual(result.runId, expected.runId, expected.name)
            XCTAssertEqual(result.by, expected.by, expected.name)
            XCTAssertEqual(result.choice, expected.choice, expected.name)
            XCTAssertEqual(result.atMs, 1_795_000_001_000, expected.name)
            XCTAssertEqual(result.serverTimeMs, 1_795_000_001_050, expected.name)
        }
    }

    // MARK: - The start verb

    func testTheStartFrameHasExactlyTheGoldensKeysAndValuesAndNoTextField() throws {
        let golden = try fixtureObject("client-device-act-perri-start.json")
        let goldenProof = try XCTUnwrap(golden["proof"] as? [String: Any])
        let proof = ActProofWire(actionId: try XCTUnwrap(goldenProof["action_id"] as? String),
                                 createdAtMs: try XCTUnwrap((goldenProof["created_at_ms"] as? NSNumber)?.uint64Value),
                                 sig: try XCTUnwrap(goldenProof["sig"] as? String))
        let frame = ClientDeviceActPerriStart(host: try XCTUnwrap(golden["host"] as? String), proof: proof)

        let object = try actJSONObject(try JSONEncoder().encode(frame))

        XCTAssertEqual(Set(object.keys), ["type", "host", "proof"], "a start names no PR, no text, no agent")
        XCTAssertEqual(Set((object["proof"] as? [String: Any] ?? [:]).keys), ["action_id", "created_at_ms", "sig"])
        XCTAssertTrue(NSDictionary(dictionary: object).isEqual(to: golden), "\(object)")
    }

    // MARK: - The signed bytes

    func testTheSignedBodyHashAndBytesAreTheDaemonsGolden() throws {
        let golden = try fixtureObject("perri-start-signed-bytes.json")
        func string(_ key: String) throws -> String { try XCTUnwrap(golden[key] as? String, key) }

        let body = ActProof.perriStartBody()

        XCTAssertEqual(body, Data(try string("body").utf8))
        XCTAssertEqual(ActProof.bodyHash(body), try string("body_sha256"))
        XCTAssertEqual(ActKind.perriStart.rawValue, try string("kind"))
        XCTAssertEqual(ActProof.perriQueueTag, try string("tag"))
        let bytes = try ActProof.actionBytes(
            kind: .perriStart, deviceId: try string("device_id"), host: try string("host"), tag: try string("tag"),
            actionId: try string("action_id"),
            createdAtMs: try XCTUnwrap((golden["created_at_ms"] as? NSNumber)?.uint64Value), body: body)
        XCTAssertEqual(bytes, actBase64urlDecode(try string("bytes_b64")))
    }

    func testASignedStartNamesItsHostAndVerifiesUnderTheDevicesKey() throws {
        let rig = ActRig()

        let envelope = try rig.client.signPerriStart(host: "mac-b", signer: rig.ownSigner)

        XCTAssertEqual(envelope.kind, .perriStart)
        XCTAssertEqual(envelope.host, "mac-b")
        XCTAssertEqual(envelope.tag, "perri")
        XCTAssertTrue(actIsLowercaseUUIDv4(envelope.actionId))
        XCTAssertEqual(envelope.createdAtMs, rig.clock.createdAtMs())
        guard case .perriStart(let message) = envelope.message else {
            return XCTFail("a start was built as \(envelope.message)")
        }
        XCTAssertEqual(message.host, "mac-b")
        XCTAssertEqual(message.proof.actionId, envelope.actionId)
        XCTAssertEqual(message.proof.createdAtMs, envelope.createdAtMs)
        let bytes = try ActProof.actionBytes(
            kind: .perriStart, deviceId: rig.credential.deviceId, host: "mac-b", tag: "perri",
            actionId: envelope.actionId, createdAtMs: envelope.createdAtMs, body: ActProof.perriStartBody())
        XCTAssertTrue(actVerifies(signature: message.proof.sig, over: bytes, publicKeyX963: rig.publicKeyX963))
        XCTAssertTrue(rig.transport.sent.isEmpty, "signing sends nothing")
    }
}
