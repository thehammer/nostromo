// NostromoKit — HostedChatGoldenTests.swift
//
// The frames a paired phone really receives for a hosted chat (read-only hosted chat, slice 2),
// decoded. The fixtures in `tests/fixtures/hosts/chat/` were captured from the Rust daemon's own
// redaction and refusal output, so they are the ground truth of the wire. They name host "studio"
// (a personal satellite), except `host_unavailable.egress_metadata.json`, which is about "kobe".
//
// What these guard:
//   * every fixture decodes to its own case (never `.unknown`) with the host its envelope names;
//   * the three refusal reasons map to their cases, and a reason this client has never heard of
//     is `.unknown` (the store reads it as "stays on the host");
//   * the turns the primary sends carry what the chat shows: redaction markers, a result cut at
//     16 KiB that says where the rest is, a quiet short result, a file target, an ask-question card;
//   * a turn survives being written to the chat cache and read back (the cache stores these).

import XCTest
@testable import NostromoKit

final class HostedChatGoldenTests: XCTestCase {

    // MARK: - Fixtures

    private enum FixtureProblem: Error { case missing, wrongShape }

    private func fixtureDirectory() -> URL {
        var url = URL(fileURLWithPath: "\(#filePath)")
        for _ in 0..<5 { url.deleteLastPathComponent() }
        return url.appendingPathComponent("tests/fixtures/hosts/chat", isDirectory: true)
    }

    private func fixtureData(_ file: String) throws -> Data {
        let url = fixtureDirectory().appendingPathComponent(file)
        guard FileManager.default.fileExists(atPath: url.path) else {
            XCTFail("fixture not found at \(url.path)")
            throw FixtureProblem.missing
        }
        return try Data(contentsOf: url)
    }

    private func hosted(_ file: String) throws -> HostedServerMsg {
        let data = try fixtureData(file)
        let result = ServerMsg.decodeHosted(from: data)
        XCTAssertEqual(result.raw, data, "decodeHosted keeps the frame as it arrived")
        return result
    }

    private func turnsFrame() throws -> (host: String?, tag: String, turns: [DaemonTurn]) {
        let frame = try hosted("session_turns.personal.json")
        guard case let .sessionTurns(tag, turns) = frame.msg else {
            XCTFail("session_turns.personal.json decoded as \(frame.msg)")
            throw FixtureProblem.wrongShape
        }
        return (frame.host, tag, turns)
    }

    private func turn(_ id: String, in turns: [DaemonTurn]) throws -> DaemonTurn {
        try XCTUnwrap(turns.first { $0.id == id }, "turn \(id) is in the fixture")
    }

    private func refusal(_ file: String) throws -> (host: String?, tag: String, reason: AttachRefusalReason) {
        let frame = try hosted(file)
        guard case let .sessionAttachRefused(tag, reason, _) = frame.msg else {
            XCTFail("\(file) decoded as \(frame.msg)")
            throw FixtureProblem.wrongShape
        }
        return (frame.host, tag, reason)
    }

    private func toolResults(_ turn: DaemonTurn) -> [(content: String, isError: Bool, meta: DaemonToolMeta)] {
        turn.blocks.compactMap { block -> (content: String, isError: Bool, meta: DaemonToolMeta)? in
            if case let .toolResult(content, isError, meta) = block { return (content, isError, meta) }
            return nil
        }
    }

    private func toolCalls(_ turn: DaemonTurn)
        -> [(name: String, summary: String, full: String, meta: DaemonToolMeta)] {
        turn.blocks.compactMap { block -> (name: String, summary: String, full: String, meta: DaemonToolMeta)? in
            if case let .toolCall(name, summary, full, meta) = block { return (name, summary, full, meta) }
            return nil
        }
    }

    // MARK: - Every fixture decodes

    func testEveryChatFixtureDecodesToItsOwnCaseWithTheHostItsEnvelopeNames() throws {
        let files = try FileManager.default.contentsOfDirectory(atPath: fixtureDirectory().path)
            .filter { $0.hasSuffix(".json") }.sorted()
        XCTAssertGreaterThanOrEqual(files.count, 9, "the golden directory must not be passed over empty")

        for file in files {
            let frame = try hosted(file)
            let expectedHost = file.hasPrefix("host_unavailable.") ? "kobe" : "studio"
            XCTAssertEqual(frame.host, expectedHost, "\(file) names its host")

            let ok: Bool
            switch frame.msg {
            case .sessionTurns:       ok = file.hasPrefix("session_turns.")
            case .sessionTurnDelta:   ok = file.hasPrefix("session_turn_delta.")
            case .sessionTurnOrigin:  ok = file.hasPrefix("session_turn_origin.")
            case .sessionAttachRefused: ok = file.hasPrefix("session_attach_refused.")
            case .hostUnavailable:    ok = file.hasPrefix("host_unavailable.")
            default:                  ok = false
            }
            XCTAssertTrue(ok, "\(file) decoded as \(frame.msg)")
        }
    }

    // MARK: - Refusals and host_unavailable

    func testTheStaysOnHostRefusalIsStudiosAnswerForCody1() throws {
        let r = try refusal("session_attach_refused.stays_on_host.json")
        XCTAssertEqual(r.host, "studio")
        XCTAssertEqual(r.tag, "cody-1")
        XCTAssertEqual(r.reason, .staysOnHost)
    }

    func testTheBusyRefusalMapsToBusy() throws {
        let r = try refusal("session_attach_refused.busy.json")
        XCTAssertEqual(r.host, "studio")
        XCTAssertEqual(r.tag, "cody-1")
        XCTAssertEqual(r.reason, .busy)
    }

    func testTheResyncRefusalMapsToResync() throws {
        let r = try refusal("session_attach_refused.resync.json")
        XCTAssertEqual(r.host, "studio")
        XCTAssertEqual(r.tag, "cody-1")
        XCTAssertEqual(r.reason, .resync)
    }

    func testARefusalReasonThisClientDoesNotKnowIsUnknownNotADecodeFailure() {
        let json = #"{"type":"session_attach_refused","tag":"cody-1","host":"studio","reason":"future_thing"}"#
        let frame = ServerMsg.decodeHosted(from: Data(json.utf8))

        XCTAssertEqual(frame.host, "studio")
        guard case let .sessionAttachRefused(tag, reason, _) = frame.msg else {
            return XCTFail("an unknown reason must still be a refusal, got \(frame.msg)")
        }
        XCTAssertEqual(tag, "cody-1")
        XCTAssertEqual(reason, .unknown)
    }

    // MARK: - kept (device sharing)

    private func sharingFixture(_ file: String) throws -> Data {
        var url = URL(fileURLWithPath: "\(#filePath)")
        for _ in 0..<5 { url.deleteLastPathComponent() }
        url.appendPathComponent("tests/fixtures/device_sharing/\(file)")
        return try Data(contentsOf: url)
    }

    private func keptRefusal(_ json: Data) throws -> (reason: AttachRefusalReason, kept: AttachKept?) {
        guard case let .sessionAttachRefused(_, reason, kept) = ServerMsg.decodeHosted(from: json).msg else {
            XCTFail("did not decode as a refusal")
            throw FixtureProblem.wrongShape
        }
        return (reason, kept)
    }

    func testTheDaemonsKeptByYouRefusalDecodesItsKept() throws {
        let r = try keptRefusal(try sharingFixture("attach-refused-kept-kept-by-you.json"))
        XCTAssertEqual(r.reason, .staysOnHost)
        XCTAssertEqual(r.kept, AttachKept(reason: .keptByYou, shareable: true))
    }

    func testTheDaemonsRemoteShellRefusalDecodesItsKept() throws {
        let r = try keptRefusal(try sharingFixture("attach-refused-kept-remote-shell.json"))
        XCTAssertEqual(r.kept, AttachKept(reason: .remoteShell, shareable: true))
    }

    func testARefusalWithoutKeptStillDecodesWithNoKept() throws {
        let r = try keptRefusal(try fixtureData("session_attach_refused.stays_on_host.json"))
        XCTAssertEqual(r.reason, .staysOnHost)
        XCTAssertNil(r.kept)
    }

    func testAnUnknownKeptReasonIsUnknownAndAMissingShareableIsFalse() throws {
        let json = #"{"type":"session_attach_refused","tag":"c","host":"h","reason":"stays_on_host","kept":{"reason":"future_code"}}"#
        let r = try keptRefusal(Data(json.utf8))
        XCTAssertEqual(r.kept, AttachKept(reason: .unknown, shareable: false))
    }

    func testAMalformedKeptDoesNotFailTheRefusal() throws {
        let json = #"{"type":"session_attach_refused","tag":"c","host":"h","reason":"stays_on_host","kept":"nope"}"#
        let r = try keptRefusal(Data(json.utf8))
        XCTAssertEqual(r.reason, .staysOnHost)
        XCTAssertNil(r.kept)
    }

    func testTheEgressMetadataHostUnavailableIsAboutKobe() throws {
        let frame = try hosted("host_unavailable.egress_metadata.json")

        XCTAssertEqual(frame.host, "kobe", "the envelope host")
        guard case let .hostUnavailable(host, reason) = frame.msg else {
            return XCTFail("decoded as \(frame.msg)")
        }
        XCTAssertEqual(host, "kobe")
        XCTAssertEqual(reason, .egressMetadata)
    }

    // MARK: - session_turns

    func testTheSnapshotIsStudiosCody1WithThreeTurns() throws {
        let frame = try turnsFrame()

        XCTAssertEqual(frame.host, "studio")
        XCTAssertEqual(frame.tag, "cody-1")
        XCTAssertEqual(frame.turns.map(\.id), ["t1", "t2", "t3"])
        XCTAssertEqual(frame.turns.map(\.isComplete), [true, true, false])
        XCTAssertEqual(frame.turns[2].userParts, ["Which one should I pick?", "Also the second option please."])
    }

    func testAToolResultCarriesTheRedactionMarkerTheDaemonPutThere() throws {
        let t1 = try turn("t1", in: try turnsFrame().turns)
        let results = toolResults(t1)

        XCTAssertEqual(results.count, 1)
        XCTAssertTrue(results[0].content.contains("[redacted: "), results[0].content)
        XCTAssertTrue(results[0].content.contains("[redacted: aws-access-key]"))
        XCTAssertTrue(results[0].isError)
    }

    func testABashCallCarriesARedactedFullInputNotTheSecret() throws {
        let t1 = try turn("t1", in: try turnsFrame().turns)
        let calls = toolCalls(t1)

        XCTAssertEqual(calls.count, 1)
        XCTAssertEqual(calls[0].name, "Bash")
        XCTAssertTrue(calls[0].full.contains("[redacted: secret-assignment]"), calls[0].full)
        XCTAssertTrue(calls[0].summary.contains("[redacted: secret-assignment]"), calls[0].summary)
        XCTAssertEqual(calls[0].meta.toolUseId, "toolu_b1")
    }

    func testALongResultEndsWithTheTruncationMarkerAndStaysWithinSixteenKiB() throws {
        let t2 = try turn("t2", in: try turnsFrame().turns)
        let results = toolResults(t2)
        let build = try XCTUnwrap(results.first { $0.meta.toolUseId == "toolu_b2" })

        XCTAssertTrue(build.content.hasSuffix("[truncated, full output on studio]"))
        XCTAssertLessThanOrEqual(build.content.utf8.count, 16 * 1024)
        XCTAssertFalse(build.isError)
    }

    func testAShortResultIsNotTruncated() throws {
        let t2 = try turn("t2", in: try turnsFrame().turns)
        let read = try XCTUnwrap(toolResults(t2).first { $0.meta.toolUseId == "toolu_r1" })

        XCTAssertEqual(read.content, "pub fn main() {}\n")
        XCTAssertFalse(read.content.contains("[truncated"))
    }

    func testAFileToolCallCarriesItsFullPathTarget() throws {
        let t2 = try turn("t2", in: try turnsFrame().turns)
        let read = try XCTUnwrap(toolCalls(t2).first { $0.name == "Read" })

        XCTAssertEqual(read.meta.target, "/Users/hammer/code/blog/src/lib.rs")
        XCTAssertEqual(read.meta.toolUseId, "toolu_r1")
        XCTAssertTrue(read.full.contains("/Users/hammer/code/blog/src/lib.rs"))
    }

    func testTheOpenTurnHoldsAnAskQuestionCardWithItsOptions() throws {
        let t3 = try turn("t3", in: try turnsFrame().turns)
        let asks: [(question: String, header: String, options: [DaemonAskOption], multi: Bool, id: String?)] =
            t3.blocks.compactMap { block -> (question: String, header: String, options: [DaemonAskOption], multi: Bool, id: String?)? in
                if case let .askQuestion(question, header, options, multi, id) = block { return (question, header, options, multi, id) }
                return nil
            }

        XCTAssertEqual(asks.count, 1)
        XCTAssertEqual(asks[0].question, "Which deploy target?")
        XCTAssertEqual(asks[0].header, "Target")
        XCTAssertEqual(asks[0].options.map(\.label), ["staging", "production"])
        XCTAssertEqual(asks[0].options.map(\.description), ["Safe to break", "Customers see it"])
        XCTAssertFalse(asks[0].multi)
        XCTAssertEqual(asks[0].id, "toolu_ask")
        XCTAssertFalse(t3.isComplete)
    }

    func testALongTextBlockEndsWithTheRestIsOnTheHostMarker() throws {
        let t3 = try turn("t3", in: try turnsFrame().turns)
        let texts: [String] = t3.blocks.compactMap { block -> String? in
            if case let .text(text, _) = block { return text }
            return nil
        }

        XCTAssertEqual(texts.count, 1)
        XCTAssertTrue(texts[0].hasSuffix("[truncated: the rest is on studio]"))
        XCTAssertLessThanOrEqual(texts[0].utf8.count, 16 * 1024)
    }

    // MARK: - Deltas and origin

    private func delta(_ file: String) throws -> DaemonTurnDelta {
        let frame = try hosted(file)
        guard case let .sessionTurnDelta(tag, delta) = frame.msg else {
            XCTFail("\(file) decoded as \(frame.msg)")
            throw FixtureProblem.wrongShape
        }
        XCTAssertEqual(frame.host, "studio")
        XCTAssertEqual(tag, "cody-1")
        return delta
    }

    func testTheTurnStartedDeltaOpensTurnT4WithARedactedPrompt() throws {
        guard case let .turnStarted(turn) = try delta("session_turn_delta.turn_started.personal.json") else {
            return XCTFail("expected turnStarted")
        }
        XCTAssertEqual(turn.id, "t4")
        XCTAssertTrue(turn.userInput.contains("[redacted: api-token]"))
        XCTAssertTrue(turn.blocks.isEmpty)
        XCTAssertFalse(turn.isComplete)
    }

    func testTheBlockAppendedDeltaCarriesARedactedToolResult() throws {
        guard case let .blockAppended(turnId, block) = try delta("session_turn_delta.block_appended.personal.json"),
              case let .toolResult(content, isError, meta) = block else {
            return XCTFail("expected blockAppended with a tool result")
        }
        XCTAssertEqual(turnId, "t4")
        XCTAssertTrue(content.contains("[redacted: secret-assignment]"))
        XCTAssertFalse(isError)
        XCTAssertEqual(meta.toolUseId, "toolu_b3")
    }

    func testTheTurnCompletedDeltaClosesTurnT4() throws {
        guard case let .turnCompleted(turnId, summary) = try delta("session_turn_delta.turn_completed.personal.json") else {
            return XCTFail("expected turnCompleted")
        }
        XCTAssertEqual(turnId, "t4")
        XCTAssertEqual(summary.durationMs, 12345)
        XCTAssertFalse(summary.isError)
    }

    func testTheOriginFrameNamesTurnT4AndALocalCommand() throws {
        let frame = try hosted("session_turn_origin.personal.json")

        XCTAssertEqual(frame.host, "studio")
        guard case let .sessionTurnOrigin(tag, turnId, origin) = frame.msg,
              case let .localCommand(command, _, output, _, _, _) = origin else {
            return XCTFail("expected a session_turn_origin with a local command, got \(frame.msg)")
        }
        XCTAssertEqual(tag, "cody-1")
        XCTAssertEqual(turnId, "t4")
        XCTAssertEqual(command, "/compact")
        XCTAssertTrue(output.contains("[redacted: api-token]"))
    }

    // MARK: - Codable round trip (what the chat cache stores)

    private func encode(_ turns: [DaemonTurn]) throws -> Data {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        return try encoder.encode(turns)
    }

    func testTheSnapshotsTurnsSurviveBeingEncodedAndDecodedAgain() throws {
        let original = try turnsFrame().turns

        let data = try encode(original)
        let back = try JSONDecoder().decode([DaemonTurn].self, from: data)

        XCTAssertEqual(back.map(\.id), original.map(\.id))
        XCTAssertEqual(back.map(\.userInput), original.map(\.userInput))
        XCTAssertEqual(back.map(\.timestamp), original.map(\.timestamp))
        XCTAssertEqual(back.map(\.isComplete), original.map(\.isComplete))
        XCTAssertEqual(back.map(\.userParts), original.map(\.userParts))
        XCTAssertEqual(back.map { $0.blocks.count }, original.map { $0.blocks.count })
        for (a, b) in zip(original, back) {
            XCTAssertEqual(b.blocks.map { String(describing: $0) }, a.blocks.map { String(describing: $0) },
                           "turn \(a.id): blocks come back as they went")
        }
        XCTAssertEqual(try encode(back), data, "a second trip changes nothing")
    }

    func testARoundTripKeepsToolInputAndOutputTextAndTheTruncationMarker() throws {
        let original = try turnsFrame().turns
        let back = try JSONDecoder().decode([DaemonTurn].self, from: try encode(original))

        let t1 = try turn("t1", in: back)
        XCTAssertTrue(toolCalls(t1)[0].full.contains("[redacted: secret-assignment]"))
        XCTAssertTrue(toolResults(t1)[0].content.contains("[redacted: aws-access-key]"))
        XCTAssertTrue(toolResults(t1)[0].isError)

        let t2 = try turn("t2", in: back)
        XCTAssertEqual(toolCalls(t2).first { $0.name == "Read" }?.meta.target, "/Users/hammer/code/blog/src/lib.rs")
        let build = try XCTUnwrap(toolResults(t2).first { $0.meta.toolUseId == "toolu_b2" })
        XCTAssertTrue(build.content.hasSuffix("[truncated, full output on studio]"))

        let t3 = try turn("t3", in: back)
        XCTAssertEqual(t3.userParts.count, 2)
        XCTAssertFalse(t3.isComplete)
        let options: [String] = t3.blocks.flatMap { block -> [String] in
            if case let .askQuestion(_, _, options, _, _) = block { return options.map(\.label) }
            return []
        }
        XCTAssertEqual(options, ["staging", "production"])
    }

    func testATurnWithAnOriginKeepsItThroughARoundTrip() throws {
        let frame = try hosted("session_turn_origin.personal.json")
        guard case let .sessionTurnOrigin(_, _, origin) = frame.msg else { return XCTFail("expected an origin") }
        let withOrigin = DaemonTurn(id: "t9", userInput: "", timestamp: nil, blocks: [.text("ok")],
                                    isComplete: true, origin: origin)

        let back = try JSONDecoder().decode([DaemonTurn].self, from: try encode([withOrigin]))

        XCTAssertEqual(back.first?.origin, origin)
        XCTAssertEqual(back.first?.id, "t9")
    }

    func testEveryKindOfBlockSurvivesARoundTrip() throws {
        let blocks: [DaemonTurnBlock] = [
            .text("hello", parentToolUseId: "toolu_parent"),
            .toolCall(toolName: "Edit", inputSummary: "Edit a.rs", inputFull: "{}",
                      meta: DaemonToolMeta(toolUseId: "u1", parentToolUseId: "p1", target: "/a.rs")),
            .toolResult(content: "", isError: false, meta: DaemonToolMeta(toolUseId: "u1")),
            .resultSummary(durationMs: 5, costUsd: 0.5, isError: false, interrupted: true),
            .errorMessage("boom"),
            .askQuestion(question: "Q?", header: "H", options: [DaemonAskOption.fixture("a", "b")],
                         multiSelect: true, toolUseId: "ask1"),
            .note(kind: "model_changed", text: "Model changed", ts: "2026-11-28T12:00:00Z"),
        ]
        let original = DaemonTurn(id: "t1", userInput: "go", timestamp: "2026-11-28T12:00:00.000Z",
                                  blocks: blocks, isComplete: false, userParts: ["a", "b"])

        let back = try JSONDecoder().decode([DaemonTurn].self, from: try encode([original]))

        XCTAssertEqual(back.count, 1)
        XCTAssertEqual(back[0].blocks.map { String(describing: $0) }, blocks.map { String(describing: $0) })
        XCTAssertEqual(back[0].userParts, ["a", "b"])
        XCTAssertEqual(back[0].timestamp, "2026-11-28T12:00:00.000Z")
    }
}

private extension DaemonAskOption {
    /// `DaemonAskOption` has no public initializer: it is built the way the wire builds it.
    static func fixture(_ label: String, _ description: String) -> DaemonAskOption {
        let json = #"{"label":"\#(label)","description":"\#(description)"}"#
        // swiftlint:disable:next force_try
        return try! JSONDecoder().decode(DaemonAskOption.self, from: Data(json.utf8))
    }
}
