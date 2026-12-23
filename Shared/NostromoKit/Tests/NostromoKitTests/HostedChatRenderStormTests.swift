// NostromoKit — HostedChatRenderStormTests.swift
//
// The iPhone's hosted chat used to rebuild its whole transcript about twenty times a second while a
// turn streamed: every `session_turn_delta` republished `turns` and `lastUpdated`, the view observed
// the whole `DaemonStore`, the rows could not be told apart, and each delta scrolled twice. What these
// guard (the Kit half; `tests/ios_policy/test_ios_chat_render_storm_policy.py` holds the view's shape):
//   * a burst of deltas inside one publish window reaches `turns` once, when the window closes, and
//     ends exactly where applying the frames one at a time would have;
//   * a snapshot, a cached open, a retirement and a stays-on-host refusal still publish at once and
//     leave no late flush behind to undo them (a refused chat must never come back);
//   * the cache still takes every delta, window or not;
//   * each publish of `turns` is counted as `chat_turns_changed`;
//   * a layout rebuilt after a change builds only the turns whose inputs changed, and its output is the
//     output of a full build;
//   * a turn's question state compares equal unless one of ITS questions changed;
//   * the chat reads only three values from `DaemonStore`, and they do not move with unrelated frames;
//   * the Latest scroll's tail follows every publish without calling it content;
//   * the two new diagnostics names.
//
// Time is the tests': a manual clock and a manual scheduler. Nothing sleeps.

import XCTest
import Combine
@testable import NostromoKit

@MainActor
final class HostedChatRenderStormTests: XCTestCase {

    private struct Rig {
        let store: HostedChatStore
        let transport: ChatFakeTransport
        let scheduler: ChatTestScheduler
        let clock: ChatTestClock
    }

    private var directory: URL!
    private var defaults: UserDefaults!

    override func setUpWithError() throws {
        directory = FileManager.default.temporaryDirectory
            .appendingPathComponent("HostedChatRenderStormTests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let suite = "HostedChatRenderStormTests-\(UUID().uuidString)"
        defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        let dir = directory!
        addTeardownBlock {
            try? FileManager.default.removeItem(at: dir)
            UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite)
        }
    }

    // MARK: Helpers

    private var window: TimeInterval { HostedChatStore.publishInterval }

    private func makeRig(cache: HostedChatCache? = nil, diag: DiagRecorder = DiagRecorder()) -> Rig {
        let transport = ChatFakeTransport()
        let scheduler = ChatTestScheduler()
        let clock = ChatTestClock()
        let store = HostedChatStore(host: "studio", tag: "cody-1", client: transport, cache: cache,
                                    connected: true, hostPresent: true, now: clock.now,
                                    schedule: { delay, action in scheduler.schedule(delay, action) },
                                    diag: diag)
        return Rig(store: store, transport: transport, scheduler: scheduler, clock: clock)
    }

    private func makeCache(clock: ChatTestClock) -> HostedChatCache {
        HostedChatCache(url: directory.appendingPathComponent("chat-cache.json"), debounce: 60, now: clock.now)
    }

    private func pump() async {
        for _ in 0..<3 {
            await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
                RunLoop.main.perform { continuation.resume() }
            }
        }
    }

    /// Delivers one frame and lets the store's main-loop hop run. Does NOT close the publish window.
    private func deliver(_ json: String, _ rig: Rig) async {
        rig.transport.frames.send(ServerMsg.decodeHosted(from: Data(json.utf8)))
        await pump()
    }

    /// The reference way: one frame at a time, the window closed after each.
    private func deliverClosingTheWindow(_ json: String, _ rig: Rig) async {
        await deliver(json, rig)
        rig.scheduler.fire(delay: window)
    }

    private func snapshot(_ ids: [String]) -> String {
        ChatFrames.snapshot(turns: ids.map { ChatFrames.turn($0, blocks: [ChatFrames.text("hi \($0)")]) })
    }

    private func started(_ id: String) -> String {
        ChatFrames.turnStarted(turn: ChatFrames.turn(id, input: "go \(id)", complete: false))
    }

    private func said(_ turnId: String, _ text: String) -> String {
        ChatFrames.blockAppended(turnId: turnId, block: ChatFrames.text(text))
    }

    private func texts(_ turn: DaemonTurn) -> [String] {
        turn.blocks.compactMap { block -> String? in
            if case let .text(text, _) = block { return text }
            return nil
        }
    }

    // MARK: - Coalescing the deltas (CR-3)

    func testAThirtyDeltaBurstPublishesTurnsOnceAndOnlyWhenThePublishWindowCloses() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(snapshot(["t1"]), rig)
        let shown = rig.store.turns
        let shownAt = rig.store.lastUpdated
        let version = rig.store.turnsVersion
        var publishes = 0
        let watch = rig.store.$turns.dropFirst().sink { _ in publishes += 1 }
        defer { watch.cancel() }

        rig.clock.advance(0.01)
        await deliver(started("t2"), rig)
        XCTAssertEqual(rig.scheduler.pendingDelays, [window], "the first delta opens the window")
        for n in 0..<30 {
            rig.clock.advance(0.01)
            await deliver(said("t2", "b\(n)"), rig)
            XCTAssertEqual(rig.scheduler.pendingDelays, [window], "delta \(n) schedules nothing more")
        }
        rig.clock.advance(0.01)
        await deliver(ChatFrames.turnCompleted(turnId: "t2"), rig)
        let lastDeltaAt = rig.clock.date
        XCTAssertEqual(rig.scheduler.pendingDelays, [window])

        XCTAssertEqual(rig.store.turns, shown, "nothing is published while the window is open")
        XCTAssertEqual(rig.store.lastUpdated, shownAt)
        XCTAssertEqual(rig.store.turnsVersion, version)
        XCTAssertEqual(publishes, 0)

        rig.clock.advance(0.05)   // the window closes after the last delta: lastUpdated is the delta's time
        rig.scheduler.fire(delay: window)

        XCTAssertEqual(publishes, 1, "a burst is one publish")
        XCTAssertEqual(rig.store.turnsVersion, version + 1)
        XCTAssertEqual(rig.store.turns.map(\.id), ["t1", "t2"])
        XCTAssertEqual(texts(rig.store.turns[1]), (0..<30).map { "b\($0)" })
        XCTAssertTrue(rig.store.turns[1].isComplete)
        XCTAssertEqual(rig.store.lastUpdated, lastDeltaAt)
        XCTAssertTrue(rig.scheduler.pendingDelays.isEmpty)
    }

    func testTheWindowReopensAfterAPublishSoTheNextDeltaIsPublishedToo() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(snapshot(["t1"]), rig)

        await deliver(said("t1", "a"), rig)
        rig.scheduler.fire(delay: window)
        XCTAssertEqual(texts(rig.store.turns[0]), ["hi t1", "a"])
        XCTAssertTrue(rig.scheduler.pendingDelays.isEmpty)

        await deliver(said("t1", "b"), rig)
        XCTAssertEqual(texts(rig.store.turns[0]), ["hi t1", "a"], "held until its own window closes")
        XCTAssertEqual(rig.scheduler.pendingDelays, [window])
        rig.scheduler.fire(delay: window)
        XCTAssertEqual(texts(rig.store.turns[0]), ["hi t1", "a", "b"])
    }

    func testABurstEndsWhereApplyingTheFramesOneAtATimeEnds() async {
        let first = ["t1", "t2"]
        let beforeSnapshot = [
            started("t3"),
            said("t3", "a"),
            started("t3"),                                            // the same turn started twice
            said("nope", "lost"),                                     // a block for a turn the chat does not have
            ChatFrames.origin(turnId: "t2", command: "/compact"),
            said("t3", "b"),
        ]
        let midBurst = snapshot(["t2", "t3", "t4"])
        let afterSnapshot = [
            started("t5"),
            said("t4", "c"),
            ChatFrames.origin(turnId: "t3", command: "/clear"),
            said("t5", "d"),
            ChatFrames.turnCompleted(turnId: "t4"),
            ChatFrames.turnCompleted(turnId: "t5"),
            said("t5", "after it completed"),
        ]

        // Reference: each frame applied alone, the window closed after it.
        let reference = makeRig()
        reference.store.open()
        await deliverClosingTheWindow(snapshot(first), reference)
        for frame in beforeSnapshot + [midBurst] + afterSnapshot {
            reference.clock.advance(1)
            await deliverClosingTheWindow(frame, reference)
        }

        // The burst: the same frames, the window closed only where the test says.
        let burst = makeRig()
        burst.store.open()
        await deliverClosingTheWindow(snapshot(first), burst)
        let held = burst.store.turns
        for frame in beforeSnapshot {
            burst.clock.advance(1)
            await deliver(frame, burst)
        }
        XCTAssertEqual(burst.store.turns, held, "the first part of the burst is still inside the window")

        burst.clock.advance(1)
        await deliver(midBurst, burst)
        XCTAssertEqual(burst.store.turns.map(\.id), ["t2", "t3", "t4"], "a snapshot publishes at once")
        XCTAssertTrue(burst.scheduler.pendingDelays.isEmpty, "and takes the flush of the deltas before it with it")

        for frame in afterSnapshot {
            burst.clock.advance(1)
            await deliver(frame, burst)
        }
        XCTAssertEqual(burst.store.turns.map(\.id), ["t2", "t3", "t4"], "deltas after the snapshot wait for the window")
        XCTAssertEqual(burst.scheduler.pendingDelays, [window])
        burst.scheduler.fire(delay: window)

        XCTAssertEqual(reference.store.turns.map(\.id), ["t2", "t3", "t4", "t5"], "sanity: the reference moved")
        XCTAssertEqual(texts(reference.store.turns[3]), ["d", "after it completed"], "sanity: the reference moved")
        XCTAssertEqual(burst.store.turns, reference.store.turns)
        XCTAssertEqual(burst.store.lastUpdated, reference.store.lastUpdated)
    }

    func testASnapshotMidBurstReplacesTheDeltasBeforeItAndTheDeltasAfterItApplyToIt() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(snapshot(["t1"]), rig)
        await deliver(started("t2"), rig)
        await deliver(said("t2", "before the snapshot"), rig)
        XCTAssertEqual(rig.store.turns.map(\.id), ["t1"])
        rig.clock.advance(1)

        await deliver(snapshot(["s1", "s2"]), rig)

        XCTAssertEqual(rig.store.turns.map(\.id), ["s1", "s2"])
        XCTAssertEqual(rig.store.lastUpdated, rig.clock.date)
        XCTAssertTrue(rig.scheduler.pendingDelays.isEmpty, "the pending flush is cancelled")
        rig.scheduler.fire(delay: window)
        XCTAssertEqual(rig.store.turns.map(\.id), ["s1", "s2"], "nothing of the earlier deltas comes back")

        await deliver(started("s3"), rig)
        rig.scheduler.fire(delay: window)
        XCTAssertEqual(rig.store.turns.map(\.id), ["s1", "s2", "s3"])
    }

    func testAnOriginFrameWaitsForTheWindowAndLeavesLastUpdatedAlone() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(snapshot(["t1", "t2"]), rig)
        rig.clock.advance(1)
        await deliver(said("t2", "x"), rig)
        let lastDeltaAt = rig.clock.date
        rig.clock.advance(1)

        await deliver(ChatFrames.origin(turnId: "t1", command: "/compact"), rig)

        XCTAssertNil(rig.store.turns[0].origin, "held until the window closes")
        rig.scheduler.fire(delay: window)
        guard case .localCommand? = rig.store.turns[0].origin else {
            return XCTFail("expected a local command origin, got \(String(describing: rig.store.turns[0].origin))")
        }
        XCTAssertEqual(texts(rig.store.turns[1]), ["hi t2", "x"])
        XCTAssertEqual(rig.store.lastUpdated, lastDeltaAt, "an origin frame is not a delta")
    }

    func testABurstThatChangesNothingPublishesNothing() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(snapshot(["t1"]), rig)
        let shown = rig.store.turns
        let version = rig.store.turnsVersion
        var publishes = 0
        let watch = rig.store.$turns.dropFirst().sink { _ in publishes += 1 }
        defer { watch.cancel() }

        await deliver(said("nope", "lost"), rig)
        await deliver(ChatFrames.turnStarted(turn: ChatFrames.turn("t1", complete: false)), rig)   // already there
        rig.scheduler.fire(delay: window)

        XCTAssertEqual(publishes, 0)
        XCTAssertEqual(rig.store.turnsVersion, version)
        XCTAssertEqual(rig.store.turns, shown)
    }

    // MARK: - What still publishes at once, and leaves no late flush behind

    func testOpeningFromTheCachePublishesAtOnceAndWaitsForNoWindow() async {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock)
        cache.store(host: "studio", tag: "cody-1",
                    turns: [DaemonTurn(id: "old", userInput: "go", timestamp: nil, blocks: [.text("before")], isComplete: true)])
        cache.flush()
        let rig = makeRig(cache: cache)

        rig.store.open()

        XCTAssertEqual(rig.store.turns.map(\.id), ["old"])
        XCTAssertFalse(rig.scheduler.pendingDelays.contains(window))
    }

    func testRetiringPublishesAtOnceAndALateFlushDoesNotBringTheChatBack() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(snapshot(["t1"]), rig)
        await deliver(started("t2"), rig)
        XCTAssertEqual(rig.scheduler.pendingDelays, [window])

        rig.store.retire()

        XCTAssertTrue(rig.store.turns.isEmpty)
        XCTAssertNil(rig.store.lastUpdated)
        XCTAssertFalse(rig.scheduler.pendingDelays.contains(window), "the pending flush is cancelled")
        rig.scheduler.fire(delay: window)
        XCTAssertTrue(rig.store.turns.isEmpty)
        XCTAssertNil(rig.store.lastUpdated)
    }

    func testAStaysOnHostRefusalPublishesAtOnceAndALateFlushDoesNotBringTheChatBack() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(snapshot(["t1"]), rig)
        await deliver(said("t1", "secret"), rig)
        XCTAssertEqual(rig.scheduler.pendingDelays, [window])

        await deliver(ChatFrames.refused(reason: "stays_on_host"), rig)

        XCTAssertEqual(rig.store.phase, .staysOnHost(nil))
        XCTAssertTrue(rig.store.turns.isEmpty)
        XCTAssertNil(rig.store.lastUpdated)
        XCTAssertFalse(rig.scheduler.pendingDelays.contains(window), "the pending flush is cancelled")
        rig.scheduler.fire(delay: window)
        XCTAssertTrue(rig.store.turns.isEmpty, "nothing of a chat that stays on the host is shown after the refusal")
        XCTAssertNil(rig.store.lastUpdated)
    }

    func testEveryDeltaReachesTheCacheWithoutWaitingForTheWindow() async {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock)
        let rig = makeRig(cache: cache)
        rig.store.open()
        await deliver(snapshot(["t1"]), rig)

        await deliver(said("t1", "kept at once"), rig)
        await deliver(started("t2"), rig)
        cache.flush()

        XCTAssertEqual(rig.store.turns.map(\.id), ["t1"], "sanity: the window is still open")
        let entry = makeCache(clock: clock).load(host: "studio", tag: "cody-1")
        XCTAssertEqual(entry?.turns.map(\.id), ["t1", "t2"])
        XCTAssertEqual(entry?.turns.first.map(texts), ["hi t1", "kept at once"])
    }

    // MARK: - Counting the publishes (chat_turns_changed)

    func testEachPublishOfTurnsIsCountedAsChatTurnsChanged() async {
        let diag = DiagRecorder(clock: ManualDiagClock(), isEnabled: true)
        let rig = makeRig(diag: diag)
        func counted() -> UInt32? {
            diag.snapshot(reason: .manual, identity: diagTestIdentity)
                .renders.first { $0.view == .chatTurnsChanged }?.count
        }
        rig.store.open()
        XCTAssertNil(counted(), "opening an empty chat publishes nothing")

        await deliver(snapshot(["t1"]), rig)
        XCTAssertEqual(counted(), 1, "a snapshot is a publish")

        await deliver(started("t2"), rig)
        for n in 0..<10 { await deliver(said("t2", "b\(n)"), rig) }
        XCTAssertEqual(counted(), 1, "a burst inside the window is none")
        rig.scheduler.fire(delay: window)
        XCTAssertEqual(counted(), 2, "and one when the window closes")

        await deliver(said("t2", "more"), rig)
        rig.scheduler.fire(delay: window)
        XCTAssertEqual(counted(), 3)

        await deliver(snapshot(["s1"]), rig)
        XCTAssertEqual(counted(), 4)
        XCTAssertEqual(Int(counted() ?? 0), rig.store.turnsVersion, "one count for every bump of turnsVersion")

        rig.store.retire()
        XCTAssertEqual(Int(counted() ?? 0), rig.store.turnsVersion)
    }

    func testTheSharedRecorderIsOffUntilSomeoneTurnsItOn() {
        XCTAssertFalse(DiagRecorder.shared.isEnabled)
    }

    // MARK: - Building only what changed (CR-2)

    private func fiveTurnRig() async -> Rig {
        let rig = makeRig()
        rig.store.open()
        await deliver(snapshot(["t1", "t2", "t3", "t4", "t5"]), rig)
        return rig
    }

    func testAppendingABlockToOneTurnBuildsOnlyThatTurnWhenTheLayoutIsReadAgain() async {
        let rig = await fiveTurnRig()
        _ = rig.store.layout
        XCTAssertEqual(rig.store.turnLayoutBuildCount, 5, "the first read builds every turn")
        let wholeBuilds = rig.store.layoutBuildCount
        _ = rig.store.layout
        XCTAssertEqual(rig.store.layoutBuildCount, wholeBuilds, "reading again with nothing changed builds nothing")

        await deliver(said("t3", "more"), rig)
        rig.scheduler.fire(delay: window)
        let layout = rig.store.layout

        XCTAssertEqual(rig.store.turnLayoutBuildCount, 6, "one turn built, four reused")
        XCTAssertEqual(rig.store.layoutBuildCount, wholeBuilds + 1)
        XCTAssertEqual(layout.turns.map(\.turn), rig.store.turns)
        XCTAssertEqual(layout.builtTurnCount, 1)
    }

    func testANewTurnAndACompletedTurnEachBuildOnlyThemselves() async {
        let rig = await fiveTurnRig()
        _ = rig.store.layout
        let base = rig.store.turnLayoutBuildCount

        await deliver(started("t6"), rig)
        rig.scheduler.fire(delay: window)
        _ = rig.store.layout
        XCTAssertEqual(rig.store.turnLayoutBuildCount, base + 1, "a new turn is the only one built")

        await deliver(ChatFrames.turnCompleted(turnId: "t6"), rig)
        rig.scheduler.fire(delay: window)
        _ = rig.store.layout
        XCTAssertEqual(rig.store.turnLayoutBuildCount, base + 2, "a turn that completes is the only one built")
    }

    func testTheWindowSlidingByOneTurnBuildsOnlyTheNewTurn() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: (0..<20).map { ChatFrames.turn("t\($0)") }), rig)
        _ = rig.store.layout
        XCTAssertEqual(rig.store.turnLayoutBuildCount, 20)

        await deliver(started("t20"), rig)
        rig.scheduler.fire(delay: window)
        let layout = rig.store.layout

        XCTAssertEqual(layout.turns.first?.turn.id, "t1", "the oldest turn went")
        XCTAssertEqual(layout.turns.last?.turn.id, "t20")
        XCTAssertEqual(rig.store.turnLayoutBuildCount, 21, "the nineteen that stayed are reused though they moved up one place")
    }

    func testTwoWindowsBetweenReadsBuildEachChangedTurnOnce() async {
        let rig = await fiveTurnRig()
        _ = rig.store.layout
        let base = rig.store.turnLayoutBuildCount

        await deliver(said("t2", "x"), rig)
        rig.scheduler.fire(delay: window)
        await deliver(said("t4", "y"), rig)
        rig.scheduler.fire(delay: window)
        _ = rig.store.layout

        XCTAssertEqual(rig.store.turnLayoutBuildCount, base + 2)
    }

    private func agentCallJSON(_ id: String) -> String {
        #"{"kind":"tool_call","tool_name":"Agent","input_summary":"Review","input_full":"{\"description\":\"Review\",\"subagent_type\":\"perri\",\"run_in_background\":true}","tool_use_id":"\#(id)"}"#
    }

    func testASubagentBlockArrivingInALaterTurnUpdatesTheRowInTheEarlierTurn() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: [
            ChatFrames.turn("t1", blocks: [agentCallJSON("ag1"),
                                           ChatFrames.toolResult(id: "ag1", content: "Async agent launched successfully.")]),
            ChatFrames.turn("t2", blocks: [ChatFrames.text("Understood.")]),
            ChatFrames.turn("t3", blocks: [ChatFrames.text("later")]),
            ChatFrames.turn("t4", blocks: [ChatFrames.text("later still")]),
        ]), rig)
        _ = rig.store.layout
        let base = rig.store.turnLayoutBuildCount

        let late = #"{"kind":"text","text":"found it","parent_tool_use_id":"ag1"}"#
        await deliver(ChatFrames.blockAppended(turnId: "t2", block: late), rig)
        rig.scheduler.fire(delay: window)
        let layout = rig.store.layout

        var entries: [HostedSubagentRow.Entry] = []
        for item in layout.turns[0].items { if case .agent(let row) = item { entries = row.entries } }
        XCTAssertEqual(entries, [.text("found it")], "the agent's row in the earlier turn shows the late text")
        XCTAssertLessThanOrEqual(rig.store.turnLayoutBuildCount - base, 2, "only the turn it landed in and the turn of the call")
        XCTAssertEqual(layout.turns, HostedChatLayout(turns: rig.store.turns, host: "studio").turns)
    }

    // MARK: - Reusing turns never changes what is drawn (CR-2)

    private func agentCall(_ id: String) -> DaemonTurnBlock {
        .toolCall(toolName: "Agent", inputSummary: "Review PR 696",
                  inputFull: "{\"description\":\"Review PR 696\",\"subagent_type\":\"perri\",\"run_in_background\":true}",
                  meta: DaemonToolMeta(toolUseId: id))
    }
    private func ack(_ id: String) -> DaemonTurnBlock {
        .toolResult(content: "Async agent launched successfully.", isError: false, meta: DaemonToolMeta(toolUseId: id))
    }
    private func subSaid(_ text: String, under parent: String) -> DaemonTurnBlock { .text(text, parentToolUseId: parent) }
    private func subCall(_ id: String, under parent: String) -> DaemonTurnBlock {
        .toolCall(toolName: "Bash", inputSummary: "ls", inputFull: "ls",
                  meta: DaemonToolMeta(toolUseId: id, parentToolUseId: parent))
    }
    private func subDone(_ id: String, under parent: String) -> DaemonTurnBlock {
        .toolResult(content: "out", isError: false, meta: DaemonToolMeta(toolUseId: id, parentToolUseId: parent))
    }
    private func plainTurn(_ id: String, _ blocks: [DaemonTurnBlock], complete: Bool = true) -> DaemonTurn {
        DaemonTurn(id: id, userInput: "input \(id)", timestamp: nil, blocks: blocks, isComplete: complete)
    }
    private func decodedTurn(_ json: String) -> DaemonTurn {
        // swiftlint:disable:next force_try
        try! JSONDecoder().decode(DaemonTurn.self, from: Data(json.utf8))
    }
    private func wakeTurn(_ id: String, agent: String, outcome: String) -> DaemonTurn {
        decodedTurn(#"""
        {"id":"\#(id)","user_input":"Agent finished","timestamp":null,"blocks":[],"is_complete":true,
         "origin":{"type":"task_wake","items":[{"task_id":"a7k2m9x1a","tool_use_id":"\#(agent)","kind":"agent",
         "outcome":"\#(outcome)","description":"Review PR 696"}]}}
        """#)
    }
    private func compactTurn(_ id: String) -> DaemonTurn {
        decodedTurn(#"""
        {"id":"\#(id)","user_input":"/compact","timestamp":null,"blocks":[],"is_complete":true,
         "origin":{"type":"local_command","command":"compact","args":"","output":"","stream":"stdout",
         "compact":{"pre_tokens":9000,"post_tokens":900}}}
        """#)
    }
    private func agents(_ turn: HostedChatLayout.Turn) -> [HostedSubagentRow] {
        turn.items.compactMap { if case .agent(let row) = $0 { return row } else { return nil } }
    }

    /// A background agent whose late blocks land in a later turn, then a compaction, a task wake that
    /// finishes it, more turns, and the window sliding past its call.
    private func streamStates() -> [[DaemonTurn]] {
        let t1 = plainTurn("t1", [.text("Running Perri"), agentCall("ag1"), ack("ag1")])
        let t2 = plainTurn("t2", [.text("Understood.")])
        let t2Late = plainTurn("t2", [subSaid("Now the plan.", under: "ag1"), subCall("b1", under: "ag1"),
                                      subDone("b1", under: "ag1"), .text("Understood.")])
        let compact = compactTurn("t3")
        let wake = wakeTurn("t4", agent: "ag1", outcome: "completed")
        let more = plainTurn("t5", [.text("ok")])
        return [
            [t1, t2],
            [t1, t2Late],
            [t1, t2Late, compact],
            [t1, t2Late, compact, wake],
            [t1, t2Late, compact, wake, more],
            [t2Late, compact, wake, more],
        ]
    }

    func testAReusedLayoutIsAlwaysWhatAFreshBuildGivesWhateverLayoutItReuses() {
        let states = streamStates()
        let layouts = states.map { HostedChatLayout(turns: $0, host: "kobe") }
        for (n, state) in states.enumerated() {
            let fresh = HostedChatLayout(turns: state, host: "kobe")
            for (m, previous) in layouts.enumerated() {
                let reused = HostedChatLayout(turns: state, host: "kobe", reusing: previous)
                XCTAssertEqual(reused.turns, fresh.turns, "state \(n) reusing state \(m)")
            }
        }
    }

    func testAReusedLayoutFollowsTheStreamThroughACompactionAndAWake() {
        let states = streamStates()
        var previous: HostedChatLayout?
        var layouts: [HostedChatLayout] = []
        for state in states {
            let next = HostedChatLayout(turns: state, host: "kobe", reusing: previous)
            layouts.append(next)
            previous = next
        }

        XCTAssertEqual(agents(layouts[1].turns[0]).first?.state, .runningInBackground)
        XCTAssertEqual(agents(layouts[1].turns[0]).first?.stepCount, 1, "the late blocks reached the earlier turn's row")
        XCTAssertEqual(agents(layouts[2].turns[0]).first?.state, .unknown,
                       "a compaction made the unchanged turn older than it: it is built again, not reused")
        XCTAssertEqual(agents(layouts[3].turns[0]).first?.state, .finished, "the wake finishes it")
        XCTAssertTrue(agents(layouts[5].turns[0]).isEmpty, "the call left the window: its row is gone")
    }

    func testBuiltTurnCountSaysHowManyTurnsWereBuiltRatherThanReused() {
        let states = streamStates()
        let fresh = HostedChatLayout(turns: states[4], host: "kobe")
        XCTAssertEqual(fresh.builtTurnCount, 5, "without `reusing` every turn is built")

        let same = HostedChatLayout(turns: states[4], host: "kobe", reusing: fresh)
        XCTAssertEqual(same.builtTurnCount, 0, "nothing changed")

        let before = HostedChatLayout(turns: Array(states[4].dropLast()), host: "kobe")
        let oneMore = HostedChatLayout(turns: states[4], host: "kobe", reusing: before)
        XCTAssertEqual(oneMore.builtTurnCount, 1, "a turn added at the end is the only one built")

        let otherHost = HostedChatLayout(turns: states[4], host: "sendai", reusing: fresh)
        XCTAssertEqual(otherHost.builtTurnCount, 5, "the host words the output, so nothing is reused across hosts")
        XCTAssertEqual(otherHost.turns, HostedChatLayout(turns: states[4], host: "sendai").turns)
    }

    func testAnUnchangedLayoutTurnComparesEqualAcrossTwoLayoutsAndAChangedOneDoesNot() {
        let t1 = plainTurn("t1", [.text("one")])
        let t2 = plainTurn("t2", [.text("two")])
        let t2More = plainTurn("t2", [.text("two"), .text("and more")])

        let a = HostedChatLayout(turns: [t1, t2], host: "kobe")
        let b = HostedChatLayout(turns: [t1, t2More], host: "kobe")

        XCTAssertEqual(a.turns[0], b.turns[0])
        XCTAssertNotEqual(a.turns[1], b.turns[1])
        XCTAssertEqual(a.turns, HostedChatLayout(turns: [t1, t2], host: "kobe").turns)
    }

    func testALayoutTurnChangesWhenOnlyAnotherTurnsBlocksChangeItsAgentRow() {
        let states = streamStates()
        let before = HostedChatLayout(turns: states[0], host: "kobe")
        let after = HostedChatLayout(turns: states[1], host: "kobe")

        XCTAssertEqual(before.turns[0].turn, after.turns[0].turn, "sanity: the call's own turn is the same")
        XCTAssertNotEqual(before.turns[0], after.turns[0], "but what it draws is not")
    }

    // MARK: - A turn's questions (CR-2)

    private let k1 = QuestionKey(toolUseId: "toolu_a", turnId: "t1", blockIndex: 1)
    private let k2 = QuestionKey(toolUseId: "toolu_b", turnId: "t2", blockIndex: 3)

    private func questions(keys: [QuestionKey], states: [QuestionKey: QuestionState] = [:],
                           progress: [QuestionKey: ControlProgress] = [:], canAnswer: Bool = true,
                           unlocking: Bool = false, inFlight: Set<QuestionKey> = []) -> HostedTurnQuestions {
        HostedTurnQuestions(keys: keys, states: states, progress: progress, canAnswer: canAnswer,
                            unlocking: unlocking, inFlight: { inFlight.contains($0) })
    }

    func testATurnsQuestionsKeepOnlyItsOwnKeys() {
        let q = questions(keys: [k1], states: [k1: .open(answerable: true), k2: .closed],
                          progress: [k1: ControlProgress(actionId: "a1", state: .sending),
                                     k2: ControlProgress(actionId: "a2", state: .stopped)],
                          inFlight: [k1, k2])

        XCTAssertEqual(Set(q.states.keys), [k1])
        XCTAssertEqual(Set(q.progress.keys), [k1])
        XCTAssertEqual(q.inFlight, [k1])
    }

    func testAnotherTurnsQuestionChangingLeavesThisTurnsQuestionsEqual() {
        let quiet = questions(keys: [k1], states: [k1: .open(answerable: true), k2: .open(answerable: true)])

        let otherAnswered = questions(keys: [k1], states: [k1: .open(answerable: true),
                                                           k2: .answered(by: "Ada's iPhone", choice: "SQLite")])
        let otherProgress = questions(keys: [k1], states: [k1: .open(answerable: true), k2: .open(answerable: true)],
                                      progress: [k2: ControlProgress(actionId: "a2", state: .sending)])
        let otherInFlight = questions(keys: [k1], states: [k1: .open(answerable: true), k2: .open(answerable: true)],
                                      inFlight: [k2])

        XCTAssertEqual(quiet, otherAnswered)
        XCTAssertEqual(quiet, otherProgress)
        XCTAssertEqual(quiet, otherInFlight)
    }

    func testThisTurnsQuestionChangingMakesItsQuestionsUnequal() {
        let open = questions(keys: [k1], states: [k1: .open(answerable: true)])

        XCTAssertNotEqual(open, questions(keys: [k1], states: [k1: .answered(by: "Ada's iPhone", choice: "SQLite")]))
        XCTAssertNotEqual(open, questions(keys: [k1], states: [k1: .open(answerable: true)],
                                          progress: [k1: ControlProgress(actionId: "a1", state: .sending)]))
        XCTAssertNotEqual(open, questions(keys: [k1], states: [k1: .open(answerable: true)], inFlight: [k1]))
        XCTAssertNotEqual(open, questions(keys: [k1], states: [k1: .open(answerable: true)], canAnswer: false))
        XCTAssertNotEqual(open, questions(keys: [k1], states: [k1: .open(answerable: true)], unlocking: true))
    }

    func testATurnWithoutQuestionsIsEqualWhateverTheChatsGatesDo() {
        let closed = questions(keys: [], canAnswer: false, unlocking: false)
        let open = questions(keys: [], states: [k2: .open(answerable: true)], canAnswer: true, unlocking: true)

        XCTAssertEqual(closed, open)
        XCTAssertFalse(open.canAnswer, "no card reads the gate, so it is not kept")
        XCTAssertFalse(open.unlocking)
        XCTAssertTrue(open.states.isEmpty)
    }

    func testALayoutTurnNamesItsQuestionsByTheirPlaceInTheDaemonTurn() {
        let option = DaemonAskOption(label: "SQLite", description: "one file")
        let turn = plainTurn("t7", [
            .text("a"),
            .askQuestion(question: "Which database?", header: "DB", options: [option], multiSelect: false, toolUseId: "toolu_q1"),
            .text("b", parentToolUseId: "?"),   // a subagent block with nowhere to go: not drawn, but it holds index 2
            .askQuestion(question: "Which cache?", header: "Cache", options: [option], multiSelect: false, toolUseId: nil),
            .text("c"),
        ])

        let laidOut = HostedChatLayout(turns: [turn, plainTurn("t8", [.text("no question")])], host: "kobe")

        XCTAssertEqual(laidOut.turns[0].questionKeys, [
            QuestionKey(toolUseId: "toolu_q1", turnId: "t7", blockIndex: 1),
            QuestionKey(toolUseId: nil, turnId: "t7", blockIndex: 3),
        ])
        XCTAssertTrue(laidOut.turns[1].questionKeys.isEmpty)
    }

    // MARK: - What the chat reads from DaemonStore (CR-1)

    private func makeDaemonStore() async -> (store: DaemonStore, transport: ChatFakeTransport) {
        let transport = ChatFakeTransport()
        let store = DaemonStore(client: transport, cache: nil, chatCache: nil, scopeDefaults: defaults)
        await pump()
        transport.connectedSubject.send(true)
        await pump()
        transport.frames.send(ServerMsg.decodeHosted(from: Data(ChatFrames.hosts(["studio", "kobe"]).utf8)))
        await pump()
        return (store, transport)
    }

    private func feed(_ json: String, to transport: ChatFakeTransport) async {
        transport.frames.send(ServerMsg.decodeHosted(from: Data(json.utf8)))
        await pump()
    }

    private func currentPR(_ repo: String, _ number: Int) -> String {
        #"{"pr_number":\#(number),"repo":"\#(repo)","title":"t","author":"a","url":"https://github.com/\#(repo)/pull/\#(number)","diff":"","stale":false,"ci_checks":[],"additions":1,"deletions":1,"changed_files":1,"head_sha":"abc","diff_too_large":false}"#
    }

    func testTheChatsInputsDoNotMoveWithFramesThatAreNotAboutThisChat() async {
        let (store, transport) = await makeDaemonStore()
        let before = store.hostedChatInputs(host: "studio", tag: "cody-1")
        XCTAssertEqual(before.chatViewMode, .focus)
        XCTAssertNil(before.focusPR)
        XCTAssertFalse(before.isReconnectingQuietly)

        let unrelated = [
            ChatFrames.hosts(["studio", "kobe", "sendai"]),
            #"{"type":"session_list_resp","sessions":[]}"#,
            #"{"type":"mother_jobs","jobs":[]}"#,
            #"{"type":"perri_state","host":"studio","tag":"other-1","queue":[],"current":\#(currentPR("o/r", 7))}"#,
            #"{"type":"perri_state","tag":"cody-1","queue":[],"current":\#(currentPR("o/r", 8))}"#,   // the paired Mac's own cody-1
        ]
        for frame in unrelated {
            await feed(frame, to: transport)
            XCTAssertEqual(store.hostedChatInputs(host: "studio", tag: "cody-1"), before, frame)
        }
    }

    func testChoosingAnotherChatViewModeChangesTheChatsInputs() async {
        let (store, transport) = await makeDaemonStore()
        let focus = store.hostedChatInputs(host: "studio", tag: "cody-1")

        store.selectChatViewMode(.allActivity)
        let all = store.hostedChatInputs(host: "studio", tag: "cody-1")
        XCTAssertNotEqual(all, focus)
        XCTAssertEqual(all.chatViewMode, .allActivity)

        store.selectChatViewMode(.focus)
        XCTAssertEqual(store.hostedChatInputs(host: "studio", tag: "cody-1"), focus)
    }

    func testThePullRequestUnderReviewInThisFocusChangesTheChatsInputs() async {
        let (store, transport) = await makeDaemonStore()
        let none = store.hostedChatInputs(host: "studio", tag: "cody-1")

        await feed(#"{"type":"perri_state","host":"studio","tag":"cody-1","queue":[],"current":\#(currentPR("o/r", 9))}"#,
                   to: transport)

        let reviewing = store.hostedChatInputs(host: "studio", tag: "cody-1")
        XCTAssertNotEqual(reviewing, none)
        XCTAssertEqual(reviewing.focusPR?.prNumber, 9)
        XCTAssertEqual(reviewing.focusPR, store.focusPR(host: "studio", tag: "cody-1"))
    }

    // MARK: - The Latest tail follows every publish (CR-4)

    private func tail(version: Int, blocks: Int = 3, turns: Int = 2) -> ConversationScroll.Tail {
        ConversationScroll.Tail(turnCount: turns, lastTurnId: "t\(turns)", lastTurnBlockCount: blocks,
                                stallCount: 0, messageCount: 0, contentVersion: version)
    }

    func testATailThatOnlyChangedItsContentVersionIsDifferentButNotNewContent() {
        let old = tail(version: 4), new = tail(version: 5)

        XCTAssertNotEqual(old, new, "the one scroll keyed on the tail must fire")
        XCTAssertFalse(ConversationScroll.appended(from: old, to: new))
        XCTAssertFalse(ConversationScroll.showsDot(from: old, to: new, atBottom: false))
    }

    func testANewBlockOrTurnIsStillAppendedWhateverTheVersionDoes() {
        XCTAssertTrue(ConversationScroll.appended(from: tail(version: 4), to: tail(version: 5, blocks: 4)))
        XCTAssertTrue(ConversationScroll.appended(from: tail(version: 4), to: tail(version: 5, turns: 3)))
        XCTAssertTrue(ConversationScroll.showsDot(from: tail(version: 4), to: tail(version: 5, blocks: 4), atBottom: false))
        XCTAssertFalse(ConversationScroll.appended(from: tail(version: 4, blocks: 4), to: tail(version: 9, blocks: 3)),
                       "a smaller count is not an append")
    }

    func testATailBuiltWithoutAVersionIsTheTailOfVersionZero() {
        let plain = ConversationScroll.Tail(turnCount: 2, lastTurnId: "t2", lastTurnBlockCount: 3, stallCount: 0, messageCount: 0)

        XCTAssertEqual(plain, tail(version: 0))
        XCTAssertEqual(plain.contentVersion, 0)
    }

    // MARK: - The two new diagnostics names

    func testTheTwoNewViewNamesHaveTheirWireSpellingAndSitBeforeOther() {
        XCTAssertEqual(DiagView.turnCard.rawValue, "turn_card")
        XCTAssertEqual(DiagView.chatTurnsChanged.rawValue, "chat_turns_changed")
        XCTAssertEqual(DiagView(rawValue: "turn_card"), .turnCard)
        XCTAssertEqual(DiagView(rawValue: "chat_turns_changed"), .chatTurnsChanged)
        XCTAssertEqual(Array(DiagView.allCases.suffix(3)), [.turnCard, .chatTurnsChanged, .other])
        XCTAssertEqual(DiagView.allCases.first, .chatContent, "the existing names keep their places")
    }

    func testRecordedRendersOfTheNewNamesComeBackInAllCasesOrderAndOnTheWireByName() throws {
        let recorder = DiagRecorder(clock: ManualDiagClock(), isEnabled: true)
        recorder.recordRender(.other)
        recorder.recordRender(.chatTurnsChanged)
        recorder.recordRender(.turnCard)
        recorder.recordRender(.turnCard)
        recorder.recordRender(.chatContent)

        let snapshot = recorder.snapshot(reason: .manual, identity: diagTestIdentity)

        XCTAssertEqual(snapshot.renders.map(\.view), [.chatContent, .turnCard, .chatTurnsChanged, .other])
        XCTAssertEqual(snapshot.renders.first { $0.view == .turnCard }?.count, 2)
        let json = String(decoding: snapshot.encodedJSON(), as: UTF8.self)
        XCTAssertTrue(json.contains(#""view":"turn_card""#), json)
        XCTAssertTrue(json.contains(#""view":"chat_turns_changed""#), json)
        let decoded = try JSONDecoder().decode(ClientDiagSnapshot.self, from: snapshot.encodedJSON())
        XCTAssertEqual(decoded.renders.map(\.view), [.chatContent, .turnCard, .chatTurnsChanged, .other])
    }
}
