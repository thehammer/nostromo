import XCTest

// Perri's review decisions and her headless run, the wire (`perri_decisions_v1`, `perri_run_v1`).
//
// Two things are pinned here.
//
//   1. The daemon's own goldens in `tests/fixtures/perri_decisions/` (the Rust tests read the same files): every
//      frame the daemon writes decodes to the right `ServerMsg` case with the right values, and every verb the
//      Mac writes equals what the daemon's golden says (the `*_without_nonce` entries are the daemon's refusal
//      cases: the Mac never writes them, so they are not compared).
//   2. Tolerance: the daemon may add a recommendation, a state, an answer, a failure. The app must keep working:
//      a word it does not know reads `.unknown`, the frame still decodes, and one decision it cannot read costs
//      only that decision.
//
// Harness notes. Each golden file is ONE JSON OBJECT of named frames (not an array like the `act` goldens), and a
// fixture path is one string literal naming `tests/fixtures/perri_decisions/`. A frame is decoded the way the
// client decodes it off the socket: `NostromodClient.decode(type_:json:raw:)`.

// MARK: - Goldens

enum PerriGoldenFiles {
    static let serverDecisions = "tests/fixtures/perri_decisions/server-perri-decisions.json"
    static let serverAnswerResult = "tests/fixtures/perri_decisions/server-perri-decision-answer-result.json"
    static let serverRunState = "tests/fixtures/perri_decisions/server-perri-run-state.json"
    static let serverRunStartResult = "tests/fixtures/perri_decisions/server-perri-run-start-result.json"
    static let clientDecisionAnswer = "tests/fixtures/perri_decisions/client-perri-decision-answer.json"
    static let clientRunStart = "tests/fixtures/perri_decisions/client-perri-run-start.json"

    private static var repoRoot: URL {
        URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()   // NostromoTests
            .deletingLastPathComponent()   // macOS
            .deletingLastPathComponent()   // <repo>
    }

    /// The golden at `path` (relative to the repo root) as the named frames it holds.
    static func frames(at path: String) throws -> [String: [String: Any]] {
        let data = try Data(contentsOf: repoRoot.appendingPathComponent(path))
        return try XCTUnwrap(try JSONSerialization.jsonObject(with: data) as? [String: [String: Any]], path)
    }

    static func raw(_ object: [String: Any]) throws -> Data { try JSONSerialization.data(withJSONObject: object) }

    static func same(_ a: [String: Any], _ b: [String: Any]) -> Bool { NSDictionary(dictionary: a).isEqual(to: b) }

    static func encoded<T: Encodable>(_ value: T) throws -> [String: Any] {
        let data = try JSONEncoder().encode(value)
        return try XCTUnwrap(try JSONSerialization.jsonObject(with: data) as? [String: Any])
    }
}

private struct WrongCase: Error {}

final class PerriDecisionsWireTests: XCTestCase {

    private let client = NostromodClient(socketPath: "/dev/null")

    private func decode(_ object: [String: Any]) throws -> ServerMsg {
        client.decode(type_: object["type"] as? String ?? "", json: object, raw: try PerriGoldenFiles.raw(object))
    }

    private func frame(_ path: String, _ name: String) throws -> [String: Any] {
        try XCTUnwrap(try PerriGoldenFiles.frames(at: path)[name], "\(path) has no frame named \(name)")
    }

    private func decisionsFrame(_ object: [String: Any]) throws -> PerriDecisionsFrame {
        guard case .perriDecisions(let wire) = try decode(object) else {
            XCTFail("\(object["type"] ?? "?") must decode to .perriDecisions")
            throw WrongCase()
        }
        return wire
    }

    private func runFrame(_ object: [String: Any]) throws -> PerriRunStateFrame {
        guard case .perriRunState(let wire) = try decode(object) else {
            XCTFail("\(object["type"] ?? "?") must decode to .perriRunState")
            throw WrongCase()
        }
        return wire
    }

    private func answerResult(_ object: [String: Any]) throws -> PerriDecisionAnswerResultWire {
        guard case .perriDecisionAnswerResult(let wire) = try decode(object) else {
            XCTFail("\(object["type"] ?? "?") must decode to .perriDecisionAnswerResult")
            throw WrongCase()
        }
        return wire
    }

    private func startResult(_ object: [String: Any]) throws -> PerriRunStartResultWire {
        guard case .perriRunStartResult(let wire) = try decode(object) else {
            XCTFail("\(object["type"] ?? "?") must decode to .perriRunStartResult")
            throw WrongCase()
        }
        return wire
    }

    private func replyDecision(_ id: String) throws -> PerriDecisionWire {
        let reply = try decisionsFrame(try frame(PerriGoldenFiles.serverDecisions, "reply"))
        return try XCTUnwrap(reply.decisions.first { $0.id == id }, "the reply golden has no decision \(id)")
    }

    private func runNamed(_ name: String) throws -> PerriRunWire {
        try XCTUnwrap(try runFrame(try frame(PerriGoldenFiles.serverRunState, name)).run, "\(name) holds a run")
    }

    private func answerResultCode(_ name: String) throws -> PerriAnswerResult {
        try answerResult(try frame(PerriGoldenFiles.serverAnswerResult, name)).result
    }

    private func startResultCode(_ name: String) throws -> PerriRunStartResult {
        try startResult(try frame(PerriGoldenFiles.serverRunStartResult, name)).result
    }

    private let iso = ISO8601DateFormatter()

    // MARK: Every golden frame decodes to its case

    func testEveryFrameInTheDecisionsGoldenIsAPerriDecisionsFrame() throws {
        let frames = try PerriGoldenFiles.frames(at: PerriGoldenFiles.serverDecisions)
        XCTAssertEqual(Set(frames.keys), ["empty", "pushed", "reply"])
        for (name, object) in frames {
            guard case .perriDecisions = try decode(object) else { XCTFail("\(name) must decode to .perriDecisions"); continue }
        }
    }

    func testEveryFrameInTheAnswerResultGoldenIsAnAnswerResult() throws {
        let frames = try PerriGoldenFiles.frames(at: PerriGoldenFiles.serverAnswerResult)
        XCTAssertFalse(frames.isEmpty)
        for (name, object) in frames {
            guard case .perriDecisionAnswerResult = try decode(object) else {
                XCTFail("\(name) must decode to .perriDecisionAnswerResult"); continue
            }
        }
    }

    func testEveryFrameInTheRunStateGoldenIsARunStateFrame() throws {
        let frames = try PerriGoldenFiles.frames(at: PerriGoldenFiles.serverRunState)
        XCTAssertFalse(frames.isEmpty)
        for (name, object) in frames {
            guard case .perriRunState = try decode(object) else { XCTFail("\(name) must decode to .perriRunState"); continue }
        }
    }

    func testEveryFrameInTheRunStartResultGoldenIsARunStartResult() throws {
        let frames = try PerriGoldenFiles.frames(at: PerriGoldenFiles.serverRunStartResult)
        XCTAssertFalse(frames.isEmpty)
        for (name, object) in frames {
            guard case .perriRunStartResult = try decode(object) else {
                XCTFail("\(name) must decode to .perriRunStartResult"); continue
            }
        }
    }

    // MARK: The decisions list

    func testTheReplyCarriesTheRequestItAnswersAndTwelveDecisionsInTheDaemonsOrder() throws {
        let reply = try decisionsFrame(try frame(PerriGoldenFiles.serverDecisions, "reply"))
        XCTAssertEqual(reply.requestId, "req-1")
        XCTAssertEqual(reply.decisions.map(\.id), [
            "open-single00000000000", "posting000000000000000", "posted-device000000000", "not-posted000000000000",
            "left-discuss0000000000", "left-request-changes00", "stale-comment000000000", "on-github0000000000000",
            "batch-open000000000000", "auto-posted00000000000", "open-auto-skip00000000", "batch-partial000000000",
        ])
    }

    func testAListThePrimaryPushesOnItsOwnHasNoRequestId() throws {
        let pushed = try decisionsFrame(try frame(PerriGoldenFiles.serverDecisions, "pushed"))
        XCTAssertNil(pushed.requestId)
        XCTAssertEqual(pushed.decisions.map(\.id), ["open-single00000000000"])
    }

    func testAnEmptyListIsEmptyAndStillAnswersItsRequest() throws {
        let empty = try decisionsFrame(try frame(PerriGoldenFiles.serverDecisions, "empty"))
        XCTAssertEqual(empty.requestId, "req-2")
        XCTAssertTrue(empty.decisions.isEmpty)
    }

    func testAnOpenSingleDecisionCarriesWhatTheCardShows() throws {
        let d = try replyDecision("open-single00000000000")
        XCTAssertEqual(d.kind, .single)
        XCTAssertEqual(d.state, .open)
        XCTAssertEqual(d.recommendation, .requestChanges)
        XCTAssertEqual(d.confidence, .medium)
        XCTAssertEqual(d.answers, [.requestChanges, .approve, .leave], "the daemon's order, leave included")
        XCTAssertEqual(d.counts, PerriDecisionCountsWire(blocking: 2, minor: 1, nit: 0))
        XCTAssertEqual(d.reasoning, "The retry loop never backs off.")
        XCTAssertFalse(d.reasoningRedacted)
        XCTAssertFalse(d.checksIncomplete)
        XCTAssertEqual(d.deniedCommands, 0)
        XCTAssertNil(d.autoSkip)
        XCTAssertNil(d.batchLabel)
        XCTAssertNil(d.answered)
        XCTAssertNil(d.outcome)

        XCTAssertEqual(d.prs.count, 1)
        let pr = try XCTUnwrap(d.prs.first)
        XCTAssertEqual(pr.repo, "sample-org/sample-app")
        XCTAssertEqual(pr.number, 6463)
        XCTAssertEqual(pr.title, "Sample change 6463")
        XCTAssertEqual(pr.author, "sample-author")
        XCTAssertEqual(pr.changedLines, 61)
        XCTAssertEqual(pr.ci, .success)
        XCTAssertFalse(pr.protected)
    }

    func testADraftCarriesItsBodyAndItsInlineCommentsWithPathLineAndSide() throws {
        let draft = try XCTUnwrap(try replyDecision("open-single00000000000").draft)
        XCTAssertEqual(draft.event, .requestChanges)
        XCTAssertEqual(draft.body, "Please handle the timeout.\n\nDetails inline.")
        XCTAssertEqual(draft.comments.count, 2)
        XCTAssertEqual(draft.comments[0].path, "app/Importer.php")
        XCTAssertEqual(draft.comments[0].line, 42)
        XCTAssertEqual(draft.comments[0].side, "right")
        XCTAssertEqual(draft.comments[0].body, "This loop never backs off.")
        XCTAssertEqual(draft.comments[1].path, "app/Legacy/Guard.php")
        XCTAssertEqual(draft.comments[1].line, 7)
        XCTAssertEqual(draft.comments[1].side, "left")
        XCTAssertEqual(draft.comments[1].body, "The guard removed here was load-bearing.")
    }

    func testADecisionWithNoDraftHasNone() throws {
        XCTAssertNil(try replyDecision("left-discuss0000000000").draft)
    }

    func testEachStateTheDaemonWritesDecodesToItsState() throws {
        let expected: [(String, PerriDecisionState)] = [
            ("open-single00000000000", .open), ("posting000000000000000", .posting), ("posted-device000000000", .posted),
            ("not-posted000000000000", .notPosted), ("left-discuss0000000000", .left),
            ("left-request-changes00", .left), ("stale-comment000000000", .stale),
            ("on-github0000000000000", .answeredOnGithub), ("batch-open000000000000", .open),
            ("auto-posted00000000000", .posted), ("open-auto-skip00000000", .open), ("batch-partial000000000", .notPosted),
        ]
        for (id, state) in expected {
            XCTAssertEqual(try replyDecision(id).state, state, id)
        }
    }

    func testWhoAnsweredIsMacDeviceGithubOrAutoWithTheGrantAutoUsed() throws {
        let mac = try XCTUnwrap(try replyDecision("posting000000000000000").answered)
        XCTAssertEqual(mac.by.kind, .mac)
        XCTAssertEqual(mac.by.name, "sample-mac")
        XCTAssertEqual(mac.answer, .approve)
        XCTAssertEqual(mac.at, iso.date(from: "2026-12-01T10:00:00Z"))
        XCTAssertNil(mac.grantId)

        let device = try XCTUnwrap(try replyDecision("posted-device000000000").answered)
        XCTAssertEqual(device.by.kind, .device)
        XCTAssertEqual(device.by.name, "Sample iPhone")

        let github = try XCTUnwrap(try replyDecision("on-github0000000000000").answered)
        XCTAssertEqual(github.by.kind, .github)

        let auto = try XCTUnwrap(try replyDecision("auto-posted00000000000").answered)
        XCTAssertEqual(auto.by.kind, .auto)
        XCTAssertEqual(auto.grantId, "grant-0001")
    }

    func testAnAnswerCanBeRequestChanges() throws {
        let answered = try XCTUnwrap(try replyDecision("not-posted000000000000").answered)
        XCTAssertEqual(answered.answer, .requestChanges)
    }

    func testAPostedDecisionCarriesTheReviewIdsAndANotPostedOneItsReason() throws {
        XCTAssertEqual(try XCTUnwrap(try replyDecision("posted-device000000000").outcome).reviewIds, [101])
        XCTAssertNil(try XCTUnwrap(try replyDecision("posted-device000000000").outcome).reason)
        let notPosted = try XCTUnwrap(try replyDecision("not-posted000000000000").outcome)
        XCTAssertEqual(notPosted.reason, .headMoved)
        XCTAssertEqual(notPosted.reviewIds, [])
    }

    func testABatchCarriesItsLabelAndEveryPR() throws {
        let open = try replyDecision("batch-open000000000000")
        XCTAssertEqual(open.kind, .batch)
        XCTAssertEqual(open.batchLabel, .dependencyBumps)
        XCTAssertEqual(open.prs.map(\.number), [7001, 7002, 7003])
        XCTAssertEqual(open.prs.map(\.protected), [false, true, false])
        XCTAssertEqual(open.answers, [.approve, .leave])

        let partial = try replyDecision("batch-partial000000000")
        XCTAssertEqual(partial.batchLabel, .trivialChanges)
        XCTAssertEqual(partial.prs.count, 2)
        XCTAssertEqual(try XCTUnwrap(partial.outcome).reviewIds, [303], "one of the two posted")
        XCTAssertEqual(try XCTUnwrap(partial.outcome).reason, .headMoved)
    }

    func testAnAutoSkipDecisionCarriesWhyAutoModeDidNotPostAndWhatPerriCouldNotCheck() throws {
        let d = try replyDecision("open-auto-skip00000000")
        XCTAssertEqual(d.autoSkip, .lowConfidence)
        XCTAssertEqual(d.confidence, .low)
        XCTAssertEqual(d.recommendation, .comment)
        XCTAssertTrue(d.checksIncomplete)
        XCTAssertEqual(d.deniedCommands, 2)
        XCTAssertTrue(d.draftSecret)
        XCTAssertTrue(d.reasoningRedacted)
        XCTAssertEqual(d.answers, [.approve, .leave])
    }

    func testALeftDecisionKeepsItsAnswersAndADiscussOneOffersNone() throws {
        XCTAssertEqual(try replyDecision("left-request-changes00").answers, [.requestChanges, .approve])
        XCTAssertEqual(try replyDecision("left-discuss0000000000").recommendation, .discuss)
        XCTAssertEqual(try replyDecision("left-discuss0000000000").answers, [])
        XCTAssertEqual(try replyDecision("stale-comment000000000").recommendation, .comment)
    }

    // MARK: The run

    func testIdleIsARunStateFrameWithNoRun() throws {
        let idle = try runFrame(try frame(PerriGoldenFiles.serverRunState, "idle"))
        XCTAssertEqual(idle.requestId, "req-1")
        XCTAssertNil(idle.run)
    }

    func testAQueuedRunAndARunningOneCarryTheirProgress() throws {
        let queued = try runNamed("queued")
        XCTAssertEqual(queued.state, .queued)
        XCTAssertEqual(queued.startedBy.kind, .mac)
        XCTAssertEqual(queued.startedAtMs, 1_796_115_600_000)
        XCTAssertNil(queued.endedAtMs)
        XCTAssertNil(queued.failure)

        let running = try runNamed("running")
        XCTAssertEqual(running.state, .running)
        XCTAssertEqual(running.total, 12)
        XCTAssertEqual(running.reviewed, 7)
        XCTAssertEqual(running.decided, 5)
        XCTAssertEqual(running.leftForHost, 2)
        XCTAssertEqual(running.waiting, 4)
        XCTAssertEqual(running.updatedAtMs, 1_796_119_200_000)
        XCTAssertNil(running.endedAtMs)
    }

    func testARunStartedFromADeviceSaysWhichDevice() throws {
        let started = try runNamed("started_by_a_device")
        XCTAssertEqual(started.state, .running)
        XCTAssertEqual(started.startedBy.kind, .device)
        XCTAssertEqual(started.startedBy.name, "Sample iPhone")
    }

    func testADoneRunCarriesItsEndAndItsTallies() throws {
        let done = try runNamed("done")
        XCTAssertEqual(done.state, .done)
        XCTAssertEqual(done.endedAtMs, 1_796_119_200_000)
        XCTAssertEqual(done.decided, 5)
        XCTAssertEqual(done.leftForHost, 7)
        XCTAssertEqual(done.waiting, 4)
        XCTAssertNil(done.failure)
    }

    func testEachFailureIsDecodedWithItsReason() throws {
        let expected: [(String, PerriRunFailure)] = [
            ("failed_github_unreachable", .githubUnreachable), ("failed_claude_unavailable", .claudeUnavailable),
            ("failed_perri_disabled", .perriDisabled),
        ]
        for (name, failure) in expected {
            let failed = try runNamed(name)
            XCTAssertEqual(failed.state, .failed, name)
            XCTAssertEqual(failed.failure, failure, name)
            XCTAssertNil(failed.stopDetail, name)
            XCTAssertEqual(failed.endedAtMs, 1_796_119_200_000, name)
        }
    }

    func testPerriStoppedCarriesEachStopDetail() throws {
        let expected: [(String, PerriStopDetail)] = [
            ("perri_stopped_session_died", .sessionDied), ("perri_stopped_daemon_restarted", .daemonRestarted),
            ("perri_stopped_timed_out", .timedOut), ("perri_stopped_spend_cap", .spendCap),
            ("perri_stopped_stopped_on_mac", .stoppedOnMac),
        ]
        for (name, detail) in expected {
            let stopped = try runNamed(name)
            XCTAssertEqual(stopped.state, .failed, name)
            XCTAssertEqual(stopped.failure, .perriStopped, name)
            XCTAssertEqual(stopped.stopDetail, detail, name)
        }
    }

    // MARK: The answer to an answer

    func testAcceptedIsAcceptedAndNamesTheRequestAndTheDecision() throws {
        let wire = try answerResult(try frame(PerriGoldenFiles.serverAnswerResult, "accepted"))
        XCTAssertEqual(wire.requestId, "req-5")
        XCTAssertEqual(wire.decisionId, "open-single00000000000")
        XCTAssertEqual(wire.result, .accepted)
    }

    func testAnsweredElsewhereSaysWhoAnsweredAndWhat() throws {
        XCTAssertEqual(try answerResultCode("answered_elsewhere_by_a_device"),
                       .answeredElsewhere(by: PerriActorWire(kind: .device, name: "Sample iPhone"), answer: .requestChanges))
        XCTAssertEqual(try answerResultCode("answered_elsewhere_by_the_mac"),
                       .answeredElsewhere(by: PerriActorWire(kind: .mac, name: "sample-mac"), answer: .approve))
        XCTAssertEqual(try answerResultCode("answered_elsewhere_by_auto"),
                       .answeredElsewhere(by: PerriActorWire(kind: .auto, name: "sample-mac"), answer: .approve))
    }

    func testTheRefusalCodesDecodeToTheirCases() throws {
        XCTAssertEqual(try answerResultCode("not_offered"), .notOffered)
        XCTAssertEqual(try answerResultCode("stale"), .stale)
        XCTAssertEqual(try answerResultCode("not_open"), .notOpen)
        XCTAssertEqual(try answerResultCode("not_operator_app"), .notOperatorApp)
        XCTAssertEqual(try answerResultCode("save_failed"), .saveFailed)
    }

    // MARK: The answer to a start

    func testStartedAndAlreadyRunningCarryTheRunId() throws {
        let started = try startResult(try frame(PerriGoldenFiles.serverRunStartResult, "started"))
        XCTAssertEqual(started.requestId, "req-5")
        XCTAssertEqual(started.result, .started(runId: "run-100000000000000000"))
        XCTAssertEqual(try startResultCode("already_running"), .alreadyRunning(runId: "run-100000000000000000"))
    }

    func testAFailedStartCarriesItsReason() throws {
        XCTAssertEqual(try startResultCode("failed_github_unreachable"), .failed(.githubUnreachable))
        XCTAssertEqual(try startResultCode("failed_claude_unavailable"), .failed(.claudeUnavailable))
        XCTAssertEqual(try startResultCode("failed_perri_disabled"), .failed(.perriDisabled))
        XCTAssertEqual(try startResultCode("failed_perri_stopped"), .failed(.perriStopped))
    }

    func testTheStartRefusalCodesDecodeToTheirCases() throws {
        XCTAssertEqual(try startResultCode("not_operator_app"), .notOperatorApp)
        XCTAssertEqual(try startResultCode("save_failed"), .saveFailed)
    }

    // MARK: What the Mac writes

    func testEveryVerbInTheAnswerGoldenIsWhatTheMacWrites() throws {
        let golden = try PerriGoldenFiles.frames(at: PerriGoldenFiles.clientDecisionAnswer)
        let written: [String: [String: Any]] = [
            "get": try PerriGoldenFiles.encoded(ClientPerriDecisionsGet(requestId: "req-1")),
            "answer": try PerriGoldenFiles.encoded(ClientPerriDecisionAnswer(
                requestId: "req-2", decisionId: "open-single00000000000", answer: .approve, operatorNonce: "nonce-1")),
            "answer_request_changes": try PerriGoldenFiles.encoded(ClientPerriDecisionAnswer(
                requestId: "req-3", decisionId: "open-single00000000000", answer: .requestChanges, operatorNonce: "nonce-1")),
        ]
        assertSame(written, golden)
    }

    func testEveryVerbInTheRunGoldenIsWhatTheMacWrites() throws {
        let golden = try PerriGoldenFiles.frames(at: PerriGoldenFiles.clientRunStart)
        let written: [String: [String: Any]] = [
            "get": try PerriGoldenFiles.encoded(ClientPerriRunGet(requestId: "req-4")),
            "start": try PerriGoldenFiles.encoded(ClientPerriRunStart(requestId: "req-1", operatorNonce: "nonce-1")),
            "stop": try PerriGoldenFiles.encoded(ClientPerriRunStop(requestId: "req-3")),
        ]
        assertSame(written, golden)
    }

    /// What the Mac writes against a golden: every entry but the daemon's `*_without_nonce` refusal cases, both
    /// ways (a new golden entry the Mac does not write fails here, so it gets looked at).
    private func assertSame(_ written: [String: [String: Any]], _ golden: [String: [String: Any]],
                            file: StaticString = #filePath, line: UInt = #line) {
        let compared = golden.filter { !$0.key.hasSuffix("_without_nonce") }
        XCTAssertEqual(Set(written.keys), Set(compared.keys), "the verbs the Mac writes and the golden's", file: file, line: line)
        for (name, expected) in compared {
            guard let sent = written[name] else { continue }
            XCTAssertTrue(PerriGoldenFiles.same(sent, expected), "\(name): sent \(sent) but the golden is \(expected)",
                          file: file, line: line)
        }
    }

    // MARK: A word this build does not know

    private func minimalPr(_ extra: [String: Any] = [:]) -> [String: Any] {
        var pr: [String: Any] = ["repo": "o/r", "number": 1]
        for (k, v) in extra { pr[k] = v }
        return pr
    }

    func testEveryWordInADecisionThisBuildDoesNotKnowReadsUnknownAndTheFrameStillDecodes() throws {
        let object: [String: Any] = [
            "type": "perri_decisions",
            "decisions": [[
                "id": "u1",
                "kind": "future_kind",
                "state": "future_state",
                "recommendation": "future_recommendation",
                "confidence": "future_confidence",
                "auto_skip": "future_auto_skip",
                "batch_label": "future_batch_label",
                "answers": ["approve", "future_answer", "leave"],
                "answered": ["by": ["kind": "future_actor", "name": "x"], "answer": "future_answer"] as [String: Any],
                "outcome": ["reason": "future_reason"],
                "draft": ["event": "future_event", "body": "b", "comments": [Any]()] as [String: Any],
                "prs": [minimalPr(["ci": "future_ci"])],
            ] as [String: Any]],
        ]
        let frame = try decisionsFrame(object)
        let d = try XCTUnwrap(frame.decisions.first, "the decision must still decode")
        XCTAssertEqual(d.id, "u1")
        XCTAssertEqual(d.kind, .unknown)
        XCTAssertEqual(d.state, .unknown)
        XCTAssertEqual(d.recommendation, .unknown)
        XCTAssertEqual(d.confidence, .unknown)
        XCTAssertEqual(d.autoSkip, .unknown)
        XCTAssertEqual(d.batchLabel, .unknown)
        XCTAssertEqual(d.answers, [.approve, .unknown, .leave], "an answer this build does not know is kept as unknown, never dropped or promoted")
        XCTAssertEqual(d.answered?.by.kind, .unknown)
        XCTAssertEqual(d.answered?.answer, .unknown)
        XCTAssertEqual(d.outcome?.reason, .unknown)
        XCTAssertEqual(d.draft?.event, .unknown)
        XCTAssertEqual(d.prs.first?.ci, .unknown)
    }

    func testARunWithWordsThisBuildDoesNotKnowStillDecodes() throws {
        let object: [String: Any] = [
            "type": "perri_run_state",
            "run": [
                "run_id": "r1", "state": "future_state", "failure": "future_failure", "stop_detail": "future_detail",
                "started_by": ["kind": "future_actor", "name": "x"],
            ] as [String: Any],
        ]
        let run = try XCTUnwrap(try runFrame(object).run, "the run must still decode")
        XCTAssertEqual(run.runId, "r1")
        XCTAssertEqual(run.state, .unknown)
        XCTAssertEqual(run.failure, .unknown)
        XCTAssertEqual(run.stopDetail, .unknown)
        XCTAssertEqual(run.startedBy.kind, .unknown)
    }

    func testAnAnswerResultCodeThisBuildDoesNotKnowReadsUnknown() throws {
        let future: [String: Any] = [
            "type": "perri_decision_answer_result", "request_id": "r", "decision_id": "d",
            "result": ["code": "future_code"],
        ]
        XCTAssertEqual(try answerResult(future).result, .unknown)

        let elsewhere: [String: Any] = [
            "type": "perri_decision_answer_result", "request_id": "r", "decision_id": "d",
            "result": ["code": "answered_elsewhere", "by": ["kind": "future_actor", "name": "x"],
                       "answer": "future_answer"] as [String: Any],
        ]
        XCTAssertEqual(try answerResult(elsewhere).result,
                       .answeredElsewhere(by: PerriActorWire(kind: .unknown, name: "x"), answer: .unknown))
    }

    func testAStartResultCodeOrReasonThisBuildDoesNotKnowReadsUnknown() throws {
        let future: [String: Any] = ["type": "perri_run_start_result", "request_id": "r", "result": ["code": "future_code"]]
        XCTAssertEqual(try startResult(future).result, .unknown)

        let failed: [String: Any] = [
            "type": "perri_run_start_result", "request_id": "r", "result": ["code": "failed", "reason": "future_reason"],
        ]
        XCTAssertEqual(try startResult(failed).result, .failed(.unknown))
    }

    func testADecisionMissingEveryOptionalFieldStillDecodes() throws {
        let object: [String: Any] = [
            "type": "perri_decisions",
            "decisions": [["id": "min1", "prs": [minimalPr()]] as [String: Any]],
        ]
        let d = try XCTUnwrap(try decisionsFrame(object).decisions.first)
        XCTAssertEqual(d.id, "min1")
        XCTAssertEqual(d.prs.map(\.number), [1])
        XCTAssertNil(d.draft)
        XCTAssertNil(d.answered)
        XCTAssertNil(d.outcome)
        XCTAssertNil(d.autoSkip)
        XCTAssertNil(d.batchLabel)
        XCTAssertEqual(d.answers, [])
        XCTAssertEqual(d.reasoning, "")
        XCTAssertEqual(d.deniedCommands, 0)
        XCTAssertFalse(d.checksIncomplete)
        XCTAssertNil(d.prs.first?.changedLines)
    }

    func testAListKeepsTheDecisionsItCanReadWhenOneCannotBeRead() throws {
        let good1: [String: Any] = ["id": "a", "prs": [minimalPr()]]
        let noId: [String: Any] = ["kind": "single", "prs": [minimalPr()]]
        let badId: [String: Any] = ["id": 5, "prs": [minimalPr()]]
        let good2: [String: Any] = ["id": "b", "prs": [minimalPr(["number": 2])]]
        let object: [String: Any] = [
            "type": "perri_decisions", "request_id": "r9", "decisions": [good1, noId, badId, good2],
        ]
        let frame = try decisionsFrame(object)
        XCTAssertEqual(frame.requestId, "r9")
        XCTAssertEqual(frame.decisions.map(\.id), ["a", "b"])
    }

    /// Decoded off the main thread with a bounded wait: a decoder that never gets past the `null` must fail this
    /// test, not hang the run.
    func testANullEntryInTheListIsSkippedAndTheDecodeFinishes() {
        let decision = #"{"id":"a","prs":[{"repo":"o/r","number":1}]}"#
        let cases: [(String, [String])] = [
            ("[null,\(decision),null]", ["a"]),
            ("[null]", []),
        ]
        for (list, expected) in cases {
            let json = #"{"type":"perri_decisions","decisions":"# + list + "}"
            let finished = expectation(description: "decoded \(list)")
            var ids: [String]?
            DispatchQueue.global().async {
                let frame = try? JSONDecoder().decode(PerriDecisionsFrame.self, from: Data(json.utf8))
                ids = frame?.decisions.map(\.id)
                finished.fulfill()
            }
            wait(for: [finished], timeout: 10)
            XCTAssertEqual(ids, expected, list)
        }
    }
}

/// Perri's auto mode on the wire (`perri_auto_v1`), from the daemon's own goldens: every frame decodes, and no word
/// in them is one this app does not know.
final class PerriAutoWireTests: XCTestCase {

    private let client = NostromodClient(socketPath: "/dev/null")

    private func decode(_ object: [String: Any]) throws -> ServerMsg {
        client.decode(type_: object["type"] as? String ?? "", json: object, raw: try PerriGoldenFiles.raw(object))
    }

    func testEveryStateInTheGoldenDecodesAndKnowsItsWords() throws {
        let frames = try PerriGoldenFiles.frames(at: "tests/fixtures/perri_decisions/server-perri-auto-state.json")
        XCTAssertGreaterThan(frames.count, 10)
        for (name, object) in frames {
            guard case .perriAutoState(let frame) = try decode(object) else { XCTFail("\(name)"); continue }
            XCTAssertNotEqual(frame.error, .unknown, name)
            guard let auto = frame.auto else { XCTAssertEqual(frame.error, .notOperatorApp, name); continue }
            XCTAssertNotEqual(auto.state, .unknown, name)
            XCTAssertNotEqual(auto.deviceArm, .unknown, name)
            XCTAssertNotEqual(auto.hostEgress, .unknown, name)
            XCTAssertNotEqual(auto.trip, .unknown, name)
            XCTAssertNotEqual(auto.lapse, .unknown, name)
            XCTAssertNotEqual(auto.whyUnavailable, .unknown, name)
            XCTAssertEqual(auto.scopeDigest.count, 43, name)
        }
        guard case .perriAutoState(let on) = try decode(try XCTUnwrap(frames["reply"])) else { return XCTFail("reply") }
        XCTAssertEqual(on.requestId, "req-1")
        XCTAssertEqual(on.auto?.state, .on)
        XCTAssertEqual(on.auto?.armedBy, PerriAutoByWire(kind: .mac, name: "mac-b"))
        XCTAssertEqual(on.auto?.postsSinceArmed, 3)
        XCTAssertEqual(on.auto?.deviceArm, .allowed)
    }

    func testEveryCardInTheGoldenDecodesAndAWorkMacsNamesNobody() throws {
        let frames = try PerriGoldenFiles.frames(at: "tests/fixtures/act/server-perri-auto-status.json")
        XCTAssertGreaterThan(frames.count, 20)
        for (name, object) in frames {
            guard case .perriAutoStatus(let frame) = try decode(object) else { XCTFail("\(name)"); continue }
            XCTAssertEqual(frame.host, "mac-b", name)
            XCTAssertNotEqual(frame.auto.state, .unknown, name)
            for minute in [frame.auto.sinceMin, frame.auto.endedMin, frame.auto.lastPostMin].compactMap({ $0 }) {
                XCTAssertEqual(minute % 60_000, 0, name)
            }
            guard name.hasPrefix("work_") else { continue }
            XCTAssertEqual(frame.auto.deviceArm, .atMacOnly, name)
            for by in [frame.auto.armedBy, frame.auto.endedBy].compactMap({ $0 }) { XCTAssertEqual(by.name, "", name) }
        }
    }

    func testTheLogRowsDecode() throws {
        let frames = try PerriGoldenFiles.frames(at: "tests/fixtures/perri_decisions/server-perri-auto-log-rows.json")
        guard case .perriAutoLogRows(let frame) = try decode(try XCTUnwrap(frames["rows"])) else { return XCTFail("rows") }
        let posted = try XCTUnwrap(frame.rows.first { $0.event == "posted" })
        XCTAssertEqual(posted.repo, "owner/repo")
        XCTAssertEqual(posted.number, 42)
        XCTAssertEqual(posted.reviewId, 1_234_567_890)
        XCTAssertEqual(frame.rows.first { $0.event == "skipped" }?.reason, "unsafe_text")
        guard case .perriAutoLogRows(let empty) = try decode(try XCTUnwrap(frames["empty"])) else { return XCTFail("empty") }
        XCTAssertEqual(empty.rows, [])
    }

    func testAWordFromANewerDaemonReadsUnknownAndTheFrameStillDecodes() throws {
        let frames = try PerriGoldenFiles.frames(at: "tests/fixtures/act/server-perri-auto-status.json")
        var object = try XCTUnwrap(frames["personal_on"])
        var auto = try XCTUnwrap(object["auto"] as? [String: Any])
        auto["state"] = "hibernating"
        auto["device_arm"] = "ask_later"
        object["auto"] = auto
        guard case .perriAutoStatus(let frame) = try decode(object) else { return XCTFail("decodes") }
        XCTAssertEqual(frame.auto.state, .unknown)
        XCTAssertEqual(frame.auto.deviceArm, .unknown)
    }
}
