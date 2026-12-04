import XCTest
import Foundation

// The Run Command wire (`run_command_v1`): the three client frames and the eight daemon frames, against the
// golden files the daemon's tests pin (`tests/fixtures/run_command/`).
//
//   * Every client frame encodes key for key to its golden JSON, and a script goes out byte for byte.
//   * Every daemon frame decodes with the fields the golden file carries; a run that has not finished has no
//     outcome; an outcome this app does not know decodes as `.unknown` (never as running).
//   * An unknown extra field is ignored; a frame that cannot be read at all is nil.
//   * `NostromodClient.decode` turns each frame into `ServerMsg.runCommand`, and this app declares
//     `run_command_ui`, which is what makes the daemon send the frames at all.

enum RunCommandFixtures {
    /// `<repo>`: the test files are three directories below the root.
    static func repoRoot(file: StaticString = #filePath) -> URL {
        var url = URL(fileURLWithPath: "\(file)")
        for _ in 0..<3 { url.deleteLastPathComponent() }
        return url
    }

    static func data(_ name: String, file: StaticString = #filePath) throws -> Data {
        try Data(contentsOf: repoRoot(file: file).appendingPathComponent("tests/fixtures/run_command/\(name)"))
    }

    static func object(_ name: String, file: StaticString = #filePath) throws -> [String: Any] {
        try XCTUnwrap(try JSONSerialization.jsonObject(with: try data(name, file: file)) as? [String: Any], name)
    }

    /// Every file in the fixture directory.
    static func allNames(file: StaticString = #filePath) throws -> [String] {
        let dir = repoRoot(file: file).appendingPathComponent("tests/fixtures/run_command")
        return try FileManager.default.contentsOfDirectory(atPath: dir.path).filter { $0.hasSuffix(".json") }.sorted()
    }
}

final class RunCommandWireTests: XCTestCase {

    private let runId = "6c1f2c0e-8a53-4a61-9f0e-3f3c5f1d2a10"
    private let runningId = "0b7d9a52-41c8-4d0b-b0a1-7a2e9c5e8d33"
    /// 2026-12-02T15:04:05Z
    private let startedAt = Date(timeIntervalSince1970: 1_796_223_845)

    private func fixture(_ name: String) throws -> Data { try RunCommandFixtures.data(name) }

    private func frame(_ name: String) throws -> RunCommandFrame {
        let object = try RunCommandFixtures.object(name)
        let type = try XCTUnwrap(object["type"] as? String, name)
        return try XCTUnwrap(RunCommandFrame.decode(type: type, raw: try fixture(name)), "\(name) did not decode")
    }

    private func jsonObject(_ data: Data) throws -> [String: Any] {
        try XCTUnwrap(try JSONSerialization.jsonObject(with: data) as? [String: Any])
    }

    // MARK: Client frames

    private func assertEncodes(_ message: RunCommandClientMessage, as fixtureName: String,
                               file: StaticString = #filePath, line: UInt = #line) throws {
        let golden = try RunCommandFixtures.object(fixtureName)
        let encoded = try jsonObject(try XCTUnwrap(message.encoded(), "did not encode", file: file, line: line))

        XCTAssertEqual(Set(encoded.keys), Set(golden.keys), "keys of \(fixtureName)", file: file, line: line)
        XCTAssertEqual(NSDictionary(dictionary: encoded), NSDictionary(dictionary: golden), fixtureName, file: file, line: line)
        XCTAssertEqual(encoded["type"] as? String, message.wireType, file: file, line: line)
    }

    func testStartWithAWorkingDirectoryEncodesToTheGoldenFrame() throws {
        try assertEncodes(.start(clientRequestId: "req-1", tag: "cody-fixture",
                                 script: "git log -3\nswift test --filter X",
                                 cwd: "/Users/example/Code/project", gesture: .modal),
                          as: "client-run-command-start.json")
    }

    func testStartWithoutAWorkingDirectoryOmitsTheCwdKey() throws {
        try assertEncodes(.start(clientRequestId: "req-2", tag: "cody-fixture", script: "pwd", cwd: nil, gesture: .cmdRun),
                          as: "client-run-command-start-home.json")
    }

    func testStopEncodesToTheGoldenFrame() throws {
        try assertEncodes(.stop(runId: runId), as: "client-run-command-stop.json")
    }

    func testARefusalReportEncodesToTheGoldenFrame() throws {
        try assertEncodes(.refusalReport(op: .run, channel: "app_control"), as: "client-run-command-refusal-report.json")
    }

    func testTheClientFramesCarryTheirWireNames() {
        XCTAssertEqual(RunCommandClientMessage.start(clientRequestId: "r", tag: "t", script: "s", cwd: nil, gesture: .modal).wireType,
                       "run_command_start")
        XCTAssertEqual(RunCommandClientMessage.stop(runId: "r").wireType, "run_command_stop")
        XCTAssertEqual(RunCommandClientMessage.refusalReport(op: .stop, channel: "app_control").wireType,
                       "run_command_refusal_report")
    }

    func testTheRefusalOpsAndGesturesHaveTheWireNamesTheDaemonExpects() {
        XCTAssertEqual(RunRefusedOp.run.rawValue, "run")
        XCTAssertEqual(RunRefusedOp.menu.rawValue, "menu")
        XCTAssertEqual(RunRefusedOp.stop.rawValue, "stop")
        XCTAssertEqual(RunGesture.modal.rawValue, "modal")
        XCTAssertEqual(RunGesture.shiftReview.rawValue, "shift_review")
        XCTAssertEqual(RunGesture.cmdRun.rawValue, "cmd_run")
    }

    func testAScriptGoesOutByteForByte() throws {
        let scripts = [
            "git log -3\nswift test --filter X",
            "echo one\n\n\necho two\n",          // blank lines and a trailing newline
            "  indented\n\tand tabbed  ",        // leading and trailing whitespace
            "printf '%s\\n' \"a \\\"quoted\\\" b\" # backslashes, quotes",
            "echo $HOME ${X:-y} `date` /usr/bin/env",
            "echo héllo wörld 日本語 🚀",
            "line1\r\nline2\r\n",
            "echo \u{1}\u{7}end",                // control bytes
        ]
        for script in scripts {
            let message = RunCommandClientMessage.start(clientRequestId: "r", tag: "t", script: script, cwd: nil, gesture: .modal)
            let sent = try jsonObject(try XCTUnwrap(message.encoded()))
            XCTAssertEqual(sent["script"] as? String, script, "script \(script.debugDescription)")
            XCTAssertEqual((sent["script"] as? String).map { Array($0.utf8) }, Array(script.utf8))
        }
    }

    // The two start shapes for offered commands are pinned against their golden files in
    // `CommandOffersWireTests`; what a run-command reader needs to know is that they are still starts.

    func testTheOfferedCommandStartsAreStillRunCommandStartsAndAPlainStartHasNoSource() throws {
        let offer = RunCommandClientMessage.startOffer(clientRequestId: "r", tag: "t", offerId: "o", sha256: "abc", gesture: .cmdRun)
        let edited = RunCommandClientMessage.startEdited(clientRequestId: "r", tag: "t", script: "s", cwd: nil,
                                                         gesture: .shiftReview, editedFromOffer: "o")
        let plain = RunCommandClientMessage.start(clientRequestId: "r", tag: "t", script: "s", cwd: nil, gesture: .modal)

        for message in [offer, edited, plain] {
            let sent = try jsonObject(try XCTUnwrap(message.encoded()))
            XCTAssertEqual(message.wireType, "run_command_start")
            XCTAssertEqual(sent["type"] as? String, "run_command_start")
            XCTAssertNotNil(sent["client_request_id"])
            XCTAssertEqual(sent["tag"] as? String, "t")
        }
        XCTAssertNil(try jsonObject(try XCTUnwrap(plain.encoded()))["source"])
        XCTAssertNil(try jsonObject(try XCTUnwrap(offer.encoded()))["script"], "an offer start has no second text")
        XCTAssertNotNil(try jsonObject(try XCTUnwrap(edited.encoded()))["script"])
    }

    func testAStartedFrameFromAnOfferKeepsItsSource() throws {
        var object = try RunCommandFixtures.object("frame-run-command-started.json")
        object["source"] = "offer"
        let raw = try JSONSerialization.data(withJSONObject: object)

        guard case .started(let run) = try XCTUnwrap(RunCommandFrame.decode(type: "run_command_started", raw: raw)) else {
            return XCTFail("not started")
        }
        XCTAssertEqual(run.source, "offer")
        XCTAssertEqual(run.script, "git log -3\nswift test --filter X")
    }

    // MARK: Server frames

    func testTheStartedFrameDecodesEveryField() throws {
        guard case .started(let run) = try frame("frame-run-command-started.json") else { return XCTFail("not started") }

        XCTAssertEqual(run.runId, runId)
        XCTAssertEqual(run.clientRequestId, "req-1")
        XCTAssertEqual(run.tag, "cody-fixture")
        XCTAssertEqual(run.script, "git log -3\nswift test --filter X")
        XCTAssertEqual(run.cwd, "/Users/example/Code/project")
        XCTAssertEqual(run.startedAt, startedAt)
        XCTAssertEqual(run.source, "typed")
        XCTAssertEqual(run.gesture, "modal")
        XCTAssertNil(run.outcome, "a run that has just started has no outcome")
    }

    func testAnOutputFrameDecodesItsTextAndOmittedCount() throws {
        XCTAssertEqual(try frame("frame-run-command-output.json"),
                       .output(RunCommandOutputWire(runId: runId, text: "building…\n", omittedLines: 0)))
        XCTAssertEqual(try frame("frame-run-command-output-omitting.json"),
                       .output(RunCommandOutputWire(runId: runId, text: "", omittedLines: 4200)))
    }

    func testAFinishedFrameWithAnExitCodeDecodesCodeDurationAndOutput() throws {
        guard case .finished(let done) = try frame("frame-run-command-finished-exit.json") else { return XCTFail("not finished") }

        XCTAssertEqual(done.runId, runId)
        XCTAssertEqual(done.outcome, .exit(code: 1))
        XCTAssertEqual(done.outcome.statusText, "exit 1")
        XCTAssertEqual(done.durationMs, 1234)
        XCTAssertEqual(done.output, RunOutput(head: "first line\nsecond line\n", tail: "last line\n", omittedLines: 98000))
    }

    func testEachOutcomeDecodesAndReadsAsItsStatusText() throws {
        let cases: [(String, RunOutcome, String, Int)] = [
            ("frame-run-command-finished-stopped.json", .stopped, "stopped", 5000),
            ("frame-run-command-finished-timed-out.json", .timedOut, "timed out", 1_800_000),
            ("frame-run-command-finished-could-not-start.json", .couldNotStart, "could not start", 0),
        ]
        for (name, outcome, text, duration) in cases {
            guard case .finished(let done) = try frame(name) else { return XCTFail("\(name) is not a finished frame") }
            XCTAssertEqual(done.runId, runId, name)
            XCTAssertEqual(done.outcome, outcome, name)
            XCTAssertEqual(done.outcome.statusText, text, name)
            XCTAssertEqual(done.durationMs, duration, name)
            XCTAssertEqual(done.output, .empty, name)
        }
        XCTAssertEqual(RunOutcome.exit(code: 0).statusText, "exit 0")
        XCTAssertEqual(RunOutcome.exit(code: 2).statusText, "exit 2")
    }

    func testARefusedFrameDecodesItsRequestCodeAndDetail() throws {
        XCTAssertEqual(try frame("frame-run-command-refused.json"),
                       .refused(RunCommandRefusedWire(clientRequestId: "req-3", code: "run_limit_reached",
                                                      detail: "3 commands are already running in this focus")))
    }

    func testARunErrorFrameNamesTheRunItCouldNotSend() throws {
        XCTAssertEqual(try frame("frame-run-command-run-error.json"),
                       .runError(runId: runningId, code: "frame_too_large"))
    }

    func testTheSnapshotFramesDecode() throws {
        XCTAssertEqual(try frame("frame-run-command-snapshot-begin.json"), .snapshotBegin(runs: 2))
        XCTAssertEqual(try frame("frame-run-command-snapshot-end.json"), .snapshotEnd(delivered: 1, failed: 1))
    }

    func testAFinishedSnapshotRunCarriesItsOutcomeAndOutput() throws {
        guard case .snapshotRun(let run) = try frame("frame-run-command-snapshot-run-finished.json") else {
            return XCTFail("not a snapshot run")
        }

        XCTAssertEqual(run.runId, runId)
        XCTAssertNil(run.clientRequestId)
        XCTAssertEqual(run.tag, "cody-fixture")
        XCTAssertEqual(run.script, "false")
        XCTAssertEqual(run.cwd, "/Users/example")
        XCTAssertEqual(run.startedAt, startedAt)
        XCTAssertEqual(run.source, "typed")
        XCTAssertEqual(run.gesture, "modal")
        XCTAssertEqual(run.outcome, .exit(code: 1))
        XCTAssertEqual(run.durationMs, 12)
        XCTAssertEqual(run.output, RunOutput(head: "first line\nsecond line\n", tail: "last line\n", omittedLines: 98000))
    }

    func testARunningSnapshotRunHasNoOutcome() throws {
        guard case .snapshotRun(let run) = try frame("frame-run-command-snapshot-run-running.json") else {
            return XCTFail("not a snapshot run")
        }

        XCTAssertEqual(run.runId, runningId)
        XCTAssertEqual(run.script, "sleep 600")
        XCTAssertNil(run.outcome, "a run still going has no outcome (so its card has a Stop)")
        XCTAssertNil(run.durationMs)
    }

    func testAnUnknownOutcomeDecodesAsUnknownAndReadsAsEnded() throws {
        var object = try RunCommandFixtures.object("frame-run-command-finished-exit.json")
        object["outcome"] = "vaporized"
        let raw = try JSONSerialization.data(withJSONObject: object)

        guard case .finished(let done) = try XCTUnwrap(RunCommandFrame.decode(type: "run_command_finished", raw: raw)) else {
            return XCTFail("not finished")
        }
        XCTAssertEqual(done.outcome, .unknown("vaporized"))
        XCTAssertEqual(done.outcome.statusText, "ended")
    }

    func testAnUnknownOutcomeInASnapshotRunStillMeansTheRunEnded() throws {
        var object = try RunCommandFixtures.object("frame-run-command-snapshot-run-finished.json")
        var run = try XCTUnwrap(object["run"] as? [String: Any])
        run["outcome"] = "vaporized"
        object["run"] = run
        let raw = try JSONSerialization.data(withJSONObject: object)

        guard case .snapshotRun(let decoded) = try XCTUnwrap(RunCommandFrame.decode(type: "run_command_snapshot_run", raw: raw)) else {
            return XCTFail("not a snapshot run")
        }
        XCTAssertEqual(decoded.outcome, .unknown("vaporized"))
    }

    // MARK: Leniency

    /// Every daemon frame in the fixture directory.
    private func serverFixtureNames() throws -> [String] {
        try RunCommandFixtures.allNames().filter { $0.hasPrefix("frame-") }
    }

    func testEveryServerFixtureDecodes() throws {
        let names = try serverFixtureNames()
        XCTAssertEqual(names.count, 13, "a new golden frame needs a test here")
        for name in names {
            let object = try RunCommandFixtures.object(name)
            let type = try XCTUnwrap(object["type"] as? String, name)
            XCTAssertTrue(RunCommandFrame.isRunCommandType(type), name)
            XCTAssertNotNil(RunCommandFrame.decode(type: type, raw: try fixture(name)), "\(name) did not decode")
        }
    }

    /// `object` with a field the app has never heard of added to it and to every object inside it.
    private func addingFutureFields(_ value: Any) -> Any {
        guard var dict = value as? [String: Any] else { return value }
        for (key, inner) in dict { dict[key] = addingFutureFields(inner) }
        dict["a_field_from_the_future"] = ["nested": [1, 2, 3]]
        return dict
    }

    func testUnknownExtraFieldsAreIgnored() throws {
        for name in try serverFixtureNames() {
            let object = try RunCommandFixtures.object(name)
            let type = try XCTUnwrap(object["type"] as? String, name)
            let extended = try JSONSerialization.data(withJSONObject: addingFutureFields(object))

            XCTAssertEqual(RunCommandFrame.decode(type: type, raw: extended),
                           RunCommandFrame.decode(type: type, raw: try fixture(name)), name)
            XCTAssertNotNil(RunCommandFrame.decode(type: type, raw: extended), name)
        }
    }

    func testAFrameThatCannotBeReadIsNil() throws {
        let garbage: [Data] = [Data(), Data("not json".utf8), Data("[]".utf8), Data("42".utf8), Data("{}".utf8), Data("{\"type\":".utf8)]
        for type in ["run_command_started", "run_command_output", "run_command_finished", "run_command_refused",
                     "run_command_snapshot_begin", "run_command_snapshot_run", "run_command_run_error"] {
            for raw in garbage {
                XCTAssertNil(RunCommandFrame.decode(type: type, raw: raw), "\(type) from \(String(decoding: raw, as: UTF8.self))")
            }
        }
    }

    func testAFrameMissingWhatIdentifiesItsRunIsNil() throws {
        for (name, key) in [("frame-run-command-started.json", "run_id"),
                            ("frame-run-command-output.json", "run_id"),
                            ("frame-run-command-finished-exit.json", "run_id"),
                            ("frame-run-command-finished-exit.json", "outcome"),
                            ("frame-run-command-run-error.json", "run_id")] {
            var object = try RunCommandFixtures.object(name)
            let type = try XCTUnwrap(object["type"] as? String)
            object[key] = nil
            let raw = try JSONSerialization.data(withJSONObject: object)
            XCTAssertNil(RunCommandFrame.decode(type: type, raw: raw), "\(name) without \(key)")
        }
    }

    func testAFrameTypeThisAppDoesNotKnowIsNil() throws {
        XCTAssertNil(RunCommandFrame.decode(type: "run_command_from_the_future", raw: Data("{\"run_id\":\"r\"}".utf8)))
        XCTAssertTrue(RunCommandFrame.isRunCommandType("run_command_from_the_future"))
        XCTAssertFalse(RunCommandFrame.isRunCommandType("terminal_staging_list"))
    }

    // MARK: ServerMsg and capability

    private func decodedMessage(fixture name: String) throws -> ServerMsg {
        let raw = try fixture(name)
        let object = try jsonObject(raw)
        return NostromodClient(socketPath: "/dev/null").decode(type_: try XCTUnwrap(object["type"] as? String), json: object, raw: raw)
    }

    func testTheClientTurnsEveryRunCommandFrameIntoAServerMessage() throws {
        for name in try serverFixtureNames() {
            let expected = try frame(name)
            let message = try decodedMessage(fixture: name)

            guard case .runCommand(let decoded) = message else { return XCTFail("\(name) decoded as \(message)") }
            XCTAssertEqual(decoded, expected, name)
        }
    }

    func testTheClientTurnsAStartedFrameIntoARunCommandServerMessage() throws {
        guard case .runCommand(.started(let run)) = try decodedMessage(fixture: "frame-run-command-started.json") else {
            return XCTFail("not a started run_command frame")
        }
        XCTAssertEqual(run.runId, runId)
        XCTAssertEqual(run.script, "git log -3\nswift test --filter X")
    }

    func testThisAppDeclaresTheRunCommandCapability() {
        XCTAssertTrue(NostromodClient.operatorCapabilities.contains("run_command_ui"),
                      "without run_command_ui the daemon sends no run frames and refuses every start")
    }
}
