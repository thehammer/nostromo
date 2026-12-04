import XCTest
import Combine

// `RunCommandStore`: every run the daemon told this app about, per focus, and the frames the app sends back.
// The daemon connection is the `transport` closure, the focus's conversation is `anchorProvider`, and time is
// a variable, so every behaviour here is exact and instant.
//
// Contract in brief:
//   * started -> output -> finished is one card for the run, with the daemon's outcome.
//   * `start` sends exactly one `run_command_start` with the script untouched; the card sits at the end of
//     the turn the focus had when the operator asked, matched back through `client_request_id`.
//   * A snapshot `begin` replaces what is held; the set is partial until the `end`; a run still going is running.
//   * A run the daemon could not send is a note, not an absence; a held run it could not finish sending is
//     marked incomplete.
//   * At most 20 finished runs per focus (a running one is never dropped); a lost connection forgets all.
//   * Refusal reports are rate limited; a flood of output keeps bounded memory and stays fast.

private final class SentFrames {
    var frames: [RunCommandClientMessage] = []
}

private final class TestClock {
    var date = Date(timeIntervalSince1970: 1_796_223_845)
}

final class RunCommandStoreTests: XCTestCase {

    private var sent: SentFrames!
    private var clock: TestClock!
    private var store: RunCommandStore!
    private var cancellables: [AnyCancellable] = []
    private var changes: [RunChange] = []

    override func setUp() {
        super.setUp()
        sent = SentFrames()
        clock = TestClock()
        let sent = self.sent!
        let clock = self.clock!
        store = RunCommandStore(transport: { sent.frames.append($0) }, now: { clock.date })
        changes = []
        cancellables = [store.changes.sink { [weak self] in self?.changes.append($0) }]
    }

    override func tearDown() {
        cancellables = []
        store = nil
        super.tearDown()
    }

    // MARK: Builders

    private func runWire(_ id: String, tag: String = "focus", requestId: String? = nil, script: String = "echo hi",
                         outcome: RunOutcome? = nil, durationMs: Int? = nil, output: RunOutput = .empty) -> RunCommandRunWire {
        RunCommandRunWire(runId: id, clientRequestId: requestId, tag: tag, script: script, cwd: "/tmp",
                          startedAt: Date(timeIntervalSince1970: 1_796_223_845), source: "typed", gesture: "modal",
                          outcome: outcome, durationMs: durationMs, output: output)
    }

    private func started(_ id: String, tag: String = "focus", requestId: String? = nil, script: String = "echo hi") {
        store.ingest(.started(runWire(id, tag: tag, requestId: requestId, script: script)))
    }

    private func printed(_ id: String, _ text: String, omitted: Int = 0) {
        store.ingest(.output(RunCommandOutputWire(runId: id, text: text, omittedLines: omitted)))
    }

    private func finish(_ id: String, _ outcome: RunOutcome = .exit(code: 0), durationMs: Int = 10,
                        output: RunOutput = .empty) {
        store.ingest(.finished(RunCommandFinishedWire(runId: id, outcome: outcome, durationMs: durationMs, output: output)))
    }

    private func runs(_ tag: String = "focus") -> [RunRecord] {
        store.entries(forTag: tag).compactMap {
            if case .run(let record) = $0 { return record }
            return nil
        }
    }

    private func record(_ id: String) throws -> RunRecord {
        try XCTUnwrap(store.record(id), "no record for \(id)")
    }

    private func jsonObject(_ data: Data?) throws -> [String: Any] {
        try XCTUnwrap(try JSONSerialization.jsonObject(with: try XCTUnwrap(data)) as? [String: Any])
    }

    // MARK: A run from start to finish

    func testARunThatStartsPrintsAndFinishesIsOneCardWithTheDaemonsOutcome() throws {
        started("r1", script: "make test")
        XCTAssertEqual(runs().count, 1)
        let running = try record("r1")
        XCTAssertTrue(running.isRunning)
        XCTAssertEqual(running.status, .running)
        XCTAssertEqual(running.script, "make test")
        XCTAssertEqual(running.tag, "focus")

        printed("r1", "compiling\n")
        printed("r1", "linking\n")
        XCTAssertEqual(store.liveText("r1"), "compiling\nlinking\n")
        XCTAssertEqual(runs().count, 1, "output does not make another card")

        finish("r1", .exit(code: 2), durationMs: 1500, output: RunOutput(head: "compiling\n", tail: "linking\n", omittedLines: 0))

        XCTAssertEqual(store.entries(forTag: "focus").count, 1)
        let done = try record("r1")
        XCTAssertFalse(done.isRunning)
        XCTAssertEqual(done.status, .finished(.exit(code: 2), durationMs: 1500))
        XCTAssertEqual(done.output, RunOutput(head: "compiling\n", tail: "linking\n", omittedLines: 0))
    }

    func testFinishingClearsTheLiveTextAndKeepsTheHeadTailAndOmittedCount() throws {
        started("r1")
        printed("r1", "line 1\n")
        XCTAssertFalse(store.liveText("r1").isEmpty)

        finish("r1", .exit(code: 0), output: RunOutput(head: "line 1\n", tail: "line 98000\n", omittedLines: 97998))

        XCTAssertEqual(store.liveText("r1"), "", "a finished run has no live text")
        let output = try record("r1").output
        XCTAssertEqual(output.head, "line 1\n")
        XCTAssertEqual(output.tail, "line 98000\n")
        XCTAssertEqual(output.omittedLines, 97998)
    }

    func testEachOutcomeBecomesTheCardsStatus() throws {
        let outcomes: [RunOutcome] = [.exit(code: 0), .exit(code: 130), .stopped, .timedOut, .couldNotStart, .unknown("vaporized")]
        for (index, outcome) in outcomes.enumerated() {
            let id = "r\(index)"
            started(id, tag: "t\(index)")
            finish(id, outcome, durationMs: index)
            XCTAssertEqual(try record(id).status, .finished(outcome, durationMs: index))
            XCTAssertFalse(try record(id).isRunning)
        }
    }

    func testRunsOfDifferentFociStaySeparateAndInStartOrder() throws {
        started("a1", tag: "alpha")
        started("b1", tag: "beta")
        started("a2", tag: "alpha")

        XCTAssertEqual(runs("alpha").map(\.runId), ["a1", "a2"])
        XCTAssertEqual(runs("beta").map(\.runId), ["b1"])
        XCTAssertTrue(runs("gamma").isEmpty)
    }

    func testOutputOrAFinishForARunThisAppNeverHeardOfChangesNothing() {
        printed("ghost", "boo\n")
        finish("ghost")

        XCTAssertTrue(store.entries(forTag: "focus").isEmpty)
        XCTAssertNil(store.record("ghost"))
        XCTAssertEqual(store.liveText("ghost"), "")
    }

    func testOutputAfterAFinishIsIgnored() throws {
        started("r1")
        finish("r1", output: RunOutput(head: "done\n", tail: "", omittedLines: 0))

        printed("r1", "late\n")

        XCTAssertEqual(store.liveText("r1"), "")
        XCTAssertEqual(try record("r1").output.head, "done\n")
    }

    func testAStartedFrameForARunAlreadyHeldDoesNotCreateASecondCard() {
        started("r1")
        started("r1")

        XCTAssertEqual(runs().count, 1)
    }

    // MARK: Changes announced

    func testStartedAnnouncesTheCardAndWhichWindowsRequestItWas() {
        started("r1", requestId: "req-1")

        XCTAssertTrue(changes.contains(.card(runId: "r1", tag: "focus")))
        XCTAssertTrue(changes.contains(.started(clientRequestId: "req-1", runId: "r1")))
    }

    func testOutputIsAnnouncedWithItsTextAndFinishAnnouncesTheCard() {
        started("r1")
        changes.removeAll()

        printed("r1", "hello\n")
        XCTAssertEqual(changes, [.output(runId: "r1", text: "hello\n")])

        changes.removeAll()
        finish("r1")
        XCTAssertTrue(changes.contains(.card(runId: "r1", tag: "focus")))
    }

    func testARefusedFrameIsAnnouncedAndCreatesNoCard() {
        let refusal = RunCommandRefusedWire(clientRequestId: "req-3", code: "run_limit_reached",
                                            detail: "3 commands are already running in this focus")

        store.ingest(.refused(refusal))

        XCTAssertEqual(changes, [.refused(refusal)])
        XCTAssertFalse(store.hasRuns)
    }

    // MARK: Sending

    func testStartSendsExactlyOneStartFrameWithTheScriptUntouched() throws {
        let script = "git log -3\n\n  echo \"it's $HOME\"\t\\n done\n"

        let requestId = store.start(tag: "focus", script: script, cwd: "/Users/example/Code/project")

        XCTAssertEqual(sent.frames.count, 1)
        guard case .start(let id, let tag, let sentScript, let cwd, let gesture) = sent.frames[0] else {
            return XCTFail("not a start frame: \(sent.frames[0])")
        }
        XCTAssertEqual(id, requestId, "start returns the request id the daemon's answer will name")
        XCTAssertFalse(requestId.isEmpty)
        XCTAssertEqual(tag, "focus")
        XCTAssertEqual(sentScript, script)
        XCTAssertEqual(Array(sentScript.utf8), Array(script.utf8))
        XCTAssertEqual(cwd, "/Users/example/Code/project")
        XCTAssertEqual(gesture, .modal, "slice 1 starts only from the modal")

        let wire = try jsonObject(sent.frames[0].encoded())
        XCTAssertEqual(wire["type"] as? String, "run_command_start")
        XCTAssertEqual(wire["script"] as? String, script)
        XCTAssertEqual(wire["client_request_id"] as? String, requestId)
        XCTAssertEqual(wire["tag"] as? String, "focus")
        XCTAssertEqual(wire["cwd"] as? String, "/Users/example/Code/project")
        XCTAssertEqual(wire["gesture"] as? String, "modal")
    }

    func testStartWithoutAWorkingDirectorySendsNoCwd() throws {
        store.start(tag: "focus", script: "pwd", cwd: nil)

        XCTAssertEqual(sent.frames.count, 1)
        guard case .start(_, _, _, let cwd, _) = sent.frames[0] else { return XCTFail("not a start frame") }
        XCTAssertNil(cwd)
        XCTAssertNil(try jsonObject(sent.frames[0].encoded())["cwd"], "the daemon runs it in its home directory")
    }

    func testEveryStartCarriesItsOwnRequestId() {
        let first = store.start(tag: "focus", script: "a", cwd: nil)
        let second = store.start(tag: "focus", script: "b", cwd: nil)

        XCTAssertNotEqual(first, second)
        XCTAssertEqual(sent.frames.count, 2)
    }

    func testStartingDoesNotCreateACardUntilTheDaemonSaysSo() {
        store.start(tag: "focus", script: "ls", cwd: nil)

        XCTAssertTrue(store.entries(forTag: "focus").isEmpty)
        XCTAssertFalse(store.hasRuns)
    }

    func testStopSendsExactlyOneStopFrameForTheRun() {
        store.stop(runId: "r1")

        XCTAssertEqual(sent.frames, [.stop(runId: "r1")])
    }

    // MARK: Where the card sits

    func testTheCardSitsAtTheTurnTheFocusHadWhenTheOperatorAsked() throws {
        let turnAtStart = UUID()
        let laterTurn = UUID()
        var newest: [String: UUID] = ["focus": turnAtStart]
        store.anchorProvider = { newest[$0] }

        let requestId = store.start(tag: "focus", script: "make", cwd: nil)
        newest["focus"] = laterTurn   // the conversation moves on before the daemon answers
        started("r1", requestId: requestId)

        XCTAssertEqual(try record("r1").anchorTurnId, turnAtStart)
        XCTAssertEqual(store.records(anchoredTo: turnAtStart, tag: "focus").map(\.runId), ["r1"])
        XCTAssertTrue(store.records(anchoredTo: laterTurn, tag: "focus").isEmpty)
    }

    func testEachStartKeepsItsOwnAnchorWhenTwoAreInFlight() throws {
        let first = UUID(), second = UUID()
        var newest = first
        store.anchorProvider = { _ in newest }

        let idA = store.start(tag: "focus", script: "a", cwd: nil)
        newest = second
        let idB = store.start(tag: "focus", script: "b", cwd: nil)
        started("rB", requestId: idB)
        started("rA", requestId: idA)

        XCTAssertEqual(try record("rA").anchorTurnId, first)
        XCTAssertEqual(try record("rB").anchorTurnId, second)
    }

    func testAFocusWithNoTurnYetGivesACardWithNoAnchor() throws {
        store.anchorProvider = { _ in nil }

        let requestId = store.start(tag: "focus", script: "ls", cwd: nil)
        started("r1", requestId: requestId)

        XCTAssertNil(try record("r1").anchorTurnId)
        XCTAssertEqual(store.entriesWithoutAnchor(forTag: "focus", loadedTurns: []).count, 1)
    }

    func testACardWhoseTurnIsNotLoadedIsListedAsHavingNoAnchor() throws {
        let turn = UUID()
        store.anchorProvider = { _ in turn }
        let requestId = store.start(tag: "focus", script: "ls", cwd: nil)
        started("r1", requestId: requestId)

        XCTAssertTrue(store.entriesWithoutAnchor(forTag: "focus", loadedTurns: [turn]).isEmpty)
        XCTAssertEqual(store.entriesWithoutAnchor(forTag: "focus", loadedTurns: []).count, 1)
    }

    // MARK: Snapshots

    func testASnapshotBeginReplacesWhatWasHeldAndTheSetIsPartialUntilTheEnd() throws {
        started("old")
        printed("old", "output\n")
        changes.removeAll()

        store.ingest(.snapshotBegin(runs: 1))

        XCTAssertTrue(store.entries(forTag: "focus").isEmpty, "a begin replaces what the app held")
        XCTAssertNil(store.record("old"))
        XCTAssertEqual(store.liveText("old"), "")
        XCTAssertFalse(store.snapshotComplete)
        XCTAssertTrue(changes.contains(.reset))

        store.ingest(.snapshotRun(runWire("new", outcome: .exit(code: 0), durationMs: 5)))
        XCTAssertFalse(store.snapshotComplete, "still partial before the end")
        XCTAssertEqual(runs().map(\.runId), ["new"])

        store.ingest(.snapshotEnd(delivered: 1, failed: 0))
        XCTAssertTrue(store.snapshotComplete)
        XCTAssertEqual(runs().map(\.runId), ["new"])
    }

    func testAnEmptySnapshotLeavesNoRunsAndIsComplete() {
        started("old")

        store.ingest(.snapshotBegin(runs: 0))
        XCTAssertFalse(store.snapshotComplete)
        store.ingest(.snapshotEnd(delivered: 0, failed: 0))

        XCTAssertTrue(store.snapshotComplete)
        XCTAssertFalse(store.hasRuns)
    }

    func testASnapshotRunStillGoingIsRunningSoItCanBeStopped() throws {
        store.ingest(.snapshotBegin(runs: 1))
        store.ingest(.snapshotRun(runWire("r1", script: "sleep 600", outcome: nil,
                                          output: RunOutput(head: "so far\n", tail: "", omittedLines: 0))))
        store.ingest(.snapshotEnd(delivered: 1, failed: 0))

        let held = try record("r1")
        XCTAssertTrue(held.isRunning)
        XCTAssertEqual(held.status, .running)
        XCTAssertEqual(held.script, "sleep 600")
        XCTAssertTrue(store.liveText("r1").contains("so far"), "what it printed before this window connected is shown")
    }

    func testARunningSnapshotRunKeepsGrowingFromLiveOutputAndThenFinishes() throws {
        store.ingest(.snapshotBegin(runs: 1))
        store.ingest(.snapshotRun(runWire("r1", outcome: nil)))
        store.ingest(.snapshotEnd(delivered: 1, failed: 0))

        printed("r1", "more\n")
        XCTAssertTrue(store.liveText("r1").hasSuffix("more\n"))

        finish("r1", .stopped, durationMs: 77)
        XCTAssertEqual(try record("r1").status, .finished(.stopped, durationMs: 77))
        XCTAssertEqual(store.liveText("r1"), "")
    }

    func testAFinishedSnapshotRunIsAFinishedCardWithItsOutput() throws {
        let output = RunOutput(head: "first line\nsecond line\n", tail: "last line\n", omittedLines: 98000)
        store.ingest(.snapshotBegin(runs: 1))
        store.ingest(.snapshotRun(runWire("r1", script: "false", outcome: .exit(code: 1), durationMs: 12, output: output)))
        store.ingest(.snapshotEnd(delivered: 1, failed: 0))

        let held = try record("r1")
        XCTAssertEqual(held.status, .finished(.exit(code: 1), durationMs: 12))
        XCTAssertEqual(held.output, output)
        XCTAssertEqual(store.liveText("r1"), "")
    }

    func testASnapshotRunWithAnOutcomeThisAppDoesNotKnowIsEndedNotRunning() throws {
        store.ingest(.snapshotBegin(runs: 1))
        store.ingest(.snapshotRun(runWire("r1", outcome: .unknown("vaporized"), durationMs: 3)))
        store.ingest(.snapshotEnd(delivered: 1, failed: 0))

        XCTAssertFalse(try record("r1").isRunning)
    }

    // MARK: A run the daemon could not send whole

    func testARunErrorForARunNotHeldIsANoteThatItCouldNotBeLoaded() {
        store.ingest(.snapshotBegin(runs: 1))     // a run of unknown focus shows in every focus
        store.ingest(.runError(runId: "lost", code: "frame_too_large"))
        store.ingest(.snapshotEnd(delivered: 0, failed: 1))

        XCTAssertTrue(store.hasRuns, "a missing run is not the same as none")
        XCTAssertEqual(allEntriesNamingRun("lost"), [.unloaded(runId: "lost")])
        XCTAssertTrue(runs().isEmpty)
    }

    /// The unloaded notes are listed after a focus's runs.
    private func allEntriesNamingRun(_ id: String) -> [RunCardEntry] {
        store.entries(forTag: "focus").filter {
            if case .unloaded(let runId) = $0 { return runId == id }
            return false
        }
    }

    func testTheSameRunErrorTwiceIsOneNote() {
        store.ingest(.runError(runId: "lost", code: "frame_too_large"))
        store.ingest(.runError(runId: "lost", code: "frame_too_large"))

        XCTAssertEqual(allEntriesNamingRun("lost").count, 1)
    }

    func testARunErrorForAHeldRunMarksItsOutputIncompleteAndKeepsTheCard() throws {
        started("r1")
        XCTAssertFalse(try record("r1").outputIncomplete)

        store.ingest(.runError(runId: "r1", code: "frame_too_large"))

        XCTAssertTrue(try record("r1").outputIncomplete)
        XCTAssertEqual(runs().map(\.runId), ["r1"], "still one card, now marked")
        XCTAssertTrue(allEntriesNamingRun("r1").isEmpty, "a held run needs no note")
    }

    // MARK: At most 20 finished runs per focus

    func testOnlyTheNewestTwentyFinishedRunsOfAFocusAreKept() {
        for i in 0..<25 {
            started("r\(i)")
            finish("r\(i)")
        }

        let kept = runs().map(\.runId)
        XCTAssertEqual(kept.count, 20)
        XCTAssertEqual(kept, (5..<25).map { "r\($0)" }, "the oldest five went, the newest twenty stayed in order")
        XCTAssertNil(store.record("r0"))
    }

    func testARunningRunIsNeverDroppedByTheFinishedLimit() throws {
        started("long")
        for i in 0..<30 {
            started("r\(i)")
            finish("r\(i)")
        }

        XCTAssertEqual(runs().count, 21, "20 finished and the one still going")
        XCTAssertTrue(try record("long").isRunning)
        XCTAssertEqual(runs().filter { !$0.isRunning }.count, 20)
    }

    func testAnotherFociFinishedRunsDoNotCountAgainstThisOne() {
        for i in 0..<20 {
            started("a\(i)", tag: "alpha")
            finish("a\(i)")
        }
        for i in 0..<20 {
            started("b\(i)", tag: "beta")
            finish("b\(i)")
        }

        XCTAssertEqual(runs("alpha").count, 20)
        XCTAssertEqual(runs("beta").count, 20)
    }

    func testASnapshotAlsoKeepsOnlyTheNewestTwentyFinishedRunsPerFocus() {
        store.ingest(.snapshotBegin(runs: 25))
        for i in 0..<25 {
            store.ingest(.snapshotRun(runWire("r\(i)", outcome: .exit(code: 0), durationMs: 1)))
        }
        store.ingest(.snapshotEnd(delivered: 25, failed: 0))

        XCTAssertEqual(runs().count, 20)
        XCTAssertEqual(runs().last?.runId, "r24")
    }

    // MARK: Connection

    func testALostConnectionForgetsEveryRun() {
        started("r1")
        printed("r1", "output\n")
        started("r2", tag: "other")
        finish("r2")
        store.ingest(.runError(runId: "lost", code: "frame_too_large"))
        changes.removeAll()

        store.connectionChanged(false)

        XCTAssertTrue(store.entries(forTag: "focus").isEmpty)
        XCTAssertTrue(store.entries(forTag: "other").isEmpty)
        XCTAssertFalse(store.hasRuns)
        XCTAssertNil(store.record("r1"))
        XCTAssertEqual(store.liveText("r1"), "")
        XCTAssertEqual(changes, [.reset])
    }

    func testAConnectionComingUpKeepsWhatIsHeldUntilItsSnapshotBegins() {
        started("r1")

        store.connectionChanged(true)

        XCTAssertEqual(runs().map(\.runId), ["r1"])
    }

    func testARunStartedAfterAReconnectIsHeldAsNormal() throws {
        started("r1")
        store.connectionChanged(false)
        store.connectionChanged(true)
        store.ingest(.snapshotBegin(runs: 0))
        store.ingest(.snapshotEnd(delivered: 0, failed: 0))

        started("r2")
        finish("r2", .exit(code: 0))

        XCTAssertEqual(runs().map(\.runId), ["r2"])
        XCTAssertEqual(try record("r2").status, .finished(.exit(code: 0), durationMs: 10))
    }

    // MARK: Refusal reports

    func testARefusalReportIsSentOnce() {
        store.reportRefusal(op: .run)

        XCTAssertEqual(sent.frames, [.refusalReport(op: .run, channel: "app_control")])
    }

    func testRefusalReportsAreLimitedToOneASecondForEachKind() {
        store.reportRefusal(op: .run)
        clock.date.addTimeInterval(0.4)
        store.reportRefusal(op: .run)
        clock.date.addTimeInterval(0.4)
        store.reportRefusal(op: .run)
        XCTAssertEqual(sent.frames.count, 1, "a burst of refused gestures is one report")

        clock.date.addTimeInterval(0.4)   // 1.2 s after the first
        store.reportRefusal(op: .run)
        XCTAssertEqual(sent.frames.count, 2)
    }

    func testEachRefusedKindHasItsOwnReportBudget() {
        store.reportRefusal(op: .run)
        store.reportRefusal(op: .menu)
        store.reportRefusal(op: .stop)
        store.reportRefusal(op: .run)

        XCTAssertEqual(sent.frames, [.refusalReport(op: .run, channel: "app_control"),
                                     .refusalReport(op: .menu, channel: "app_control"),
                                     .refusalReport(op: .stop, channel: "app_control")])
    }

    func testAReportAMinuteLaterIsSentAgain() {
        store.reportRefusal(op: .stop)
        clock.date.addTimeInterval(60)
        store.reportRefusal(op: .stop)

        XCTAssertEqual(sent.frames.count, 2)
    }

    // MARK: A flood of output

    func testAFloodOfOutputKeepsTheLiveTextBoundedAndStaysFast() {
        started("flood")
        let frames = 100_000
        var biggest = 0

        let began = Date()
        for i in 0..<frames {
            printed("flood", "output line number \(i)\n")
            if i % 5_000 == 0 { biggest = max(biggest, store.liveText("flood").utf8.count) }
        }
        let elapsed = Date().timeIntervalSince(began)

        let live = store.liveText("flood")
        biggest = max(biggest, live.utf8.count)
        XCTAssertLessThanOrEqual(biggest, RunCommandStore.liveCeiling, "the live text never grows past its ceiling")
        XCTAssertFalse(live.isEmpty)
        XCTAssertTrue(live.hasSuffix("output line number \(frames - 1)\n"), "what is kept is the newest output")
        XCTAssertLessThan(elapsed, 5, "100,000 frames took \(elapsed) s")
    }

    func testAFloodOfOutputInOneRunLeavesAnotherRunsLiveTextAlone() {
        started("quiet")
        printed("quiet", "quiet line\n")
        started("flood")
        for i in 0..<20_000 { printed("flood", "output line number \(i)\n") }

        XCTAssertEqual(store.liveText("quiet"), "quiet line\n")
    }

    func testAFloodThenAFinishClearsTheLiveTextAndKeepsTheDaemonsHeadAndTail() throws {
        started("flood")
        for i in 0..<20_000 { printed("flood", "output line number \(i)\n") }

        finish("flood", .exit(code: 0), output: RunOutput(head: "output line number 0\n", tail: "output line number 19999\n", omittedLines: 19_998))

        XCTAssertEqual(store.liveText("flood"), "")
        XCTAssertEqual(try record("flood").output, RunOutput(head: "output line number 0\n", tail: "output line number 19999\n", omittedLines: 19_998))
    }

    func testOneHugeOutputFrameIsBoundedToo() {
        started("big")

        printed("big", String(repeating: "x", count: 1_000_000) + "\nend\n")

        XCTAssertLessThanOrEqual(store.liveText("big").utf8.count, RunCommandStore.liveCeiling)
        XCTAssertTrue(store.liveText("big").hasSuffix("end\n"))
    }

    func testAnOutputFrameThatOnlyCountsOmittedLinesAddsNoText() throws {
        started("r1")
        printed("r1", "kept\n")

        printed("r1", "", omitted: 4200)

        XCTAssertEqual(store.liveText("r1"), "kept\n")
        XCTAssertEqual(try record("r1").liveOmitted, 4200)
        XCTAssertTrue(try record("r1").isRunning)
    }

    // MARK: Expansion

    func testExpandingACardIsRememberedAndAnnouncedAndForgottenWhenTheConnectionDrops() {
        started("r1")
        changes.removeAll()

        store.setExpanded("r1", true)
        XCTAssertTrue(store.isExpanded("r1"))
        XCTAssertEqual(changes, [.card(runId: "r1", tag: "focus")])

        store.setExpanded("r1", false)
        XCTAssertFalse(store.isExpanded("r1"))

        store.setExpanded("r1", true)
        store.connectionChanged(false)
        XCTAssertFalse(store.isExpanded("r1"))
    }

    // MARK: Which focus a "could not be loaded" note belongs to

    // An error frame names only a run id. The store remembers each run's focus from the frames that named it,
    // so the note shows in that focus (and only there) even after the run's card was dropped; a run it never
    // heard of shows as ONE neutral note in every focus's list (never a guessed focus, never nothing), whether or
    // not a Run Command sheet is open.

    /// The ids of the "could not be loaded" notes `entries(forTag:)` holds for `tag`.
    private func notes(_ tag: String) -> [String] {
        store.entries(forTag: tag).compactMap {
            if case .unloaded(let runId) = $0 { return runId }
            return nil
        }
    }

    private func notesWithoutAnchor(_ tag: String) -> [String] {
        store.entriesWithoutAnchor(forTag: tag, loadedTurns: []).compactMap {
            if case .unloaded(let runId) = $0 { return runId }
            return nil
        }
    }

    /// The tag of every card change announced, nil for a change that names no focus.
    private func cardTags() -> [String?] {
        changes.compactMap {
            if case .card(_, let tag) = $0 { return .some(tag) }
            return nil
        }
    }

    private func assertNoteShowsOnlyIn(_ tag: String, others: [String], runId: String, _ why: String,
                                       file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertEqual(notes(tag), [runId], "\(why): the note is in \(tag)", file: file, line: line)
        XCTAssertEqual(notesWithoutAnchor(tag), [runId], "\(why): and in \(tag)'s cards with no anchor", file: file, line: line)
        for other in others {
            XCTAssertEqual(notes(other), [], "\(why): the note must not show in \(other)", file: file, line: line)
            XCTAssertEqual(notesWithoutAnchor(other), [], "\(why): nor in \(other)'s cards with no anchor", file: file, line: line)
        }
    }

    func testAnErrorForARunStartedInOneFocusShowsOnlyThere() {
        started("r1", tag: "A")

        store.ingest(.snapshotBegin(runs: 1))     // the card is dropped
        store.ingest(.runError(runId: "r1", code: "frame_too_large"))

        assertNoteShowsOnlyIn("A", others: ["B", "focus"], runId: "r1", "a started run, dropped by a snapshot begin")
    }

    func testAnErrorForARunKnownFromASnapshotShowsOnlyInItsFocus() {
        store.ingest(.snapshotBegin(runs: 1))
        store.ingest(.snapshotRun(runWire("r1", tag: "A", outcome: .exit(code: 0), durationMs: 5)))
        store.ingest(.snapshotEnd(delivered: 1, failed: 0))

        store.ingest(.snapshotBegin(runs: 1))     // the next snapshot drops it, then cannot send it whole
        store.ingest(.runError(runId: "r1", code: "frame_too_large"))
        store.ingest(.snapshotEnd(delivered: 0, failed: 1))

        assertNoteShowsOnlyIn("A", others: ["B"], runId: "r1", "a snapshot run")
    }

    func testAnErrorForARunWhoseConnectionDroppedShowsOnlyInItsFocus() {
        started("r1", tag: "A")

        store.connectionChanged(false)
        store.connectionChanged(true)
        store.ingest(.snapshotBegin(runs: 1))
        store.ingest(.runError(runId: "r1", code: "frame_too_large"))

        assertNoteShowsOnlyIn("A", others: ["B"], runId: "r1", "after a disconnect")
    }

    func testAnErrorForARunTrimmedByTheFinishedLimitShowsOnlyInItsFocus() {
        for i in 0..<25 {
            started("r\(i)", tag: "A")
            finish("r\(i)")
        }
        XCTAssertNil(store.record("r0"), "harness: the oldest run was trimmed")

        store.ingest(.runError(runId: "r0", code: "frame_too_large"))

        assertNoteShowsOnlyIn("A", others: ["B"], runId: "r0", "a trimmed run")
    }

    func testAnErrorForAKnownRunNeverShowsInTheFocusThatHasTheSheetOpen() {
        started("r1", tag: "A")
        store.ingest(.snapshotBegin(runs: 1))
        store.setPresenting(tag: "B")

        store.ingest(.runError(runId: "r1", code: "frame_too_large"))

        assertNoteShowsOnlyIn("A", others: ["B"], runId: "r1", "a known run while B's sheet is open")
    }

    /// `notes(tag)` and `notesWithoutAnchor(tag)` are exactly `[runId]` (the note once, not twice) for every focus.
    private func assertNoteShowsOnceInEveryFocus(_ tags: [String], runId: String, _ why: String,
                                                 file: StaticString = #filePath, line: UInt = #line) {
        for tag in tags {
            XCTAssertEqual(notes(tag), [runId], "\(why): one note in \(tag)", file: file, line: line)
            XCTAssertEqual(notesWithoutAnchor(tag), [runId], "\(why): and in \(tag)'s cards with no anchor",
                           file: file, line: line)
        }
    }

    func testAnErrorForARunNeverSeenIsOneNeutralNoteInEveryFocusWhenNoSheetIsOpen() {
        XCTAssertNil(store.presentingTag, "harness: no sheet is open")

        store.ingest(.runError(runId: "never-seen", code: "frame_too_large"))

        assertNoteShowsOnceInEveryFocus(["A", "B", "focus", "focus-1", "focus-2"], runId: "never-seen", "no sheet open")
        XCTAssertTrue(store.hasRuns, "a missing run is not the same as none")
    }

    func testAnErrorForARunNeverSeenShowsInEveryFocusWhetherOrNotASheetIsOpen() {
        store.ingest(.runError(runId: "never-seen", code: "frame_too_large"))

        store.setPresenting(tag: "B")
        assertNoteShowsOnceInEveryFocus(["A", "B"], runId: "never-seen", "B's sheet opened")

        store.setPresenting(tag: nil)
        assertNoteShowsOnceInEveryFocus(["A", "B"], runId: "never-seen", "the sheet closed")
    }

    func testAnErrorForARunNeverSeenWhileASheetIsOpenStillShowsInEveryFocus() {
        store.setPresenting(tag: "B")

        store.ingest(.runError(runId: "never-seen", code: "frame_too_large"))

        assertNoteShowsOnceInEveryFocus(["A", "B"], runId: "never-seen", "an error while B's sheet is open")
    }

    func testTheSameErrorForARunNeverSeenTwiceIsStillOneNoteInEveryFocus() {
        store.ingest(.runError(runId: "never-seen", code: "frame_too_large"))
        store.ingest(.runError(runId: "never-seen", code: "frame_too_large"))

        assertNoteShowsOnceInEveryFocus(["focus-1", "focus-2"], runId: "never-seen", "reported twice")
    }

    func testANeverSeenRunsNoteAndAKnownRunsNoteShowWhereEachBelongs() {
        started("r1", tag: "A")
        store.ingest(.snapshotBegin(runs: 1))
        store.ingest(.runError(runId: "r1", code: "frame_too_large"))
        store.ingest(.runError(runId: "never-seen", code: "frame_too_large"))

        XCTAssertEqual(Set(notes("A")), ["r1", "never-seen"], "A: its own run's note and the neutral one")
        XCTAssertEqual(notes("B"), ["never-seen"], "B: only the neutral one")
    }

    func testAnErrorFrameRefreshesOnlyTheFocusOfTheRun() {
        started("r1", tag: "A")
        store.ingest(.snapshotBegin(runs: 1))
        changes.removeAll()

        store.ingest(.runError(runId: "r1", code: "frame_too_large"))

        XCTAssertTrue(changes.contains(.card(runId: "r1", tag: "A")), "A refreshes: \(changes)")
        XCTAssertFalse(cardTags().contains { $0 == nil }, "no refresh without a focus (it would redraw every one): \(changes)")
        XCTAssertEqual(Set(cardTags().compactMap { $0 }), ["A"], "only A: \(changes)")
    }

    func testAnErrorFrameForAHeldRunRefreshesOnlyItsFocus() {
        started("r1", tag: "A")
        changes.removeAll()

        store.ingest(.runError(runId: "r1", code: "frame_too_large"))

        XCTAssertEqual(Set(cardTags().compactMap { $0 }), ["A"], "\(changes)")
        XCTAssertFalse(cardTags().contains { $0 == nil }, "\(changes)")
    }

    func testAnErrorForARunNeverSeenAnnouncesACardChangeForEveryFocus() {
        store.ingest(.runError(runId: "never-seen", code: "frame_too_large"))

        XCTAssertTrue(changes.contains(.card(runId: "never-seen", tag: nil)),
                      "a card change with no focus redraws every focus's list: \(changes)")
        XCTAssertEqual(cardTags().count, 1, "once: \(changes)")
    }

    func testAnErrorForARunNeverSeenAnnouncesTheSameWhileASheetIsOpen() {
        store.setPresenting(tag: "B")
        changes.removeAll()

        store.ingest(.runError(runId: "never-seen", code: "frame_too_large"))

        XCTAssertTrue(changes.contains(.card(runId: "never-seen", tag: nil)), "\(changes)")
        XCTAssertEqual(cardTags().count, 1, "\(changes)")
    }

    func testOpeningAndClosingASheetChangesNoNoteAndAnnouncesNothing() {
        changes.removeAll()
        store.setPresenting(tag: "B")
        store.setPresenting(tag: nil)
        XCTAssertTrue(changes.isEmpty, "no note, nothing to redraw (\(changes))")

        store.ingest(.runError(runId: "never-seen", code: "frame_too_large"))
        changes.removeAll()

        store.setPresenting(tag: "B")
        store.setPresenting(tag: nil)
        XCTAssertTrue(changes.isEmpty, "the neutral note shows the same with or without a sheet: \(changes)")
        assertNoteShowsOnceInEveryFocus(["A", "B"], runId: "never-seen", "after a sheet opened and closed")
    }

    // MARK: Connection state

    func testTheStoreKnowsWhetherTheDaemonConnectionIsUp() {
        XCTAssertTrue(store.isConnected, "a new store has nothing to be disconnected from")

        store.connectionChanged(false)
        XCTAssertFalse(store.isConnected)

        store.connectionChanged(true)
        XCTAssertTrue(store.isConnected)
    }

    func testPresentingTagIsWhatWasSetAndNilWhenCleared() {
        XCTAssertNil(store.presentingTag)
        store.setPresenting(tag: "A")
        XCTAssertEqual(store.presentingTag, "A")
        store.setPresenting(tag: nil)
        XCTAssertNil(store.presentingTag)
    }
}
