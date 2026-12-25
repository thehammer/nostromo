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
//   * the two new diagnostics names;
//   * (stage 2) a deferred publish builds its layout off the main actor: one build in flight at a time,
//     the window that closed meanwhile remembered, a stale build never overwriting a newer publish;
//   * (stage 2) while the last turn streams, the other turns' layout values, question state and notice
//     roles stay equal, so their rows are not redrawn; a new Agent call or a task wake in the last turn
//     builds only the turns whose own inputs changed;
//   * (stage 2) `chat_deltas` counts applied turn deltas; the reply cache holds a turn's worth of blocks.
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

    private func makeRig(cache: HostedChatCache? = nil, diag: DiagRecorder = DiagRecorder(),
                         layoutExecutor: HostedChatLayoutExecutor = .inline) -> Rig {
        let transport = ChatFakeTransport()
        let scheduler = ChatTestScheduler()
        let clock = ChatTestClock()
        let store = HostedChatStore(host: "studio", tag: "cody-1", client: transport, cache: cache,
                                    connected: true, hostPresent: true, now: clock.now,
                                    schedule: { delay, action in scheduler.schedule(delay, action) },
                                    diag: diag, layoutExecutor: layoutExecutor)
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

    func testTheNewViewNamesHaveTheirWireSpellingAndSitBeforeOther() {
        XCTAssertEqual(DiagView.turnCard.rawValue, "turn_card")
        XCTAssertEqual(DiagView.chatTurnsChanged.rawValue, "chat_turns_changed")
        XCTAssertEqual(DiagView.chatDeltas.rawValue, "chat_deltas")
        XCTAssertEqual(DiagView(rawValue: "turn_card"), .turnCard)
        XCTAssertEqual(DiagView(rawValue: "chat_turns_changed"), .chatTurnsChanged)
        XCTAssertEqual(DiagView(rawValue: "chat_deltas"), .chatDeltas)
        XCTAssertEqual(Array(DiagView.allCases.suffix(4)), [.turnCard, .chatTurnsChanged, .chatDeltas, .other])
        XCTAssertEqual(DiagView.allCases.first, .chatContent, "the existing names keep their places")
    }

    func testRecordedRendersOfTheNewNamesComeBackInAllCasesOrderAndOnTheWireByName() throws {
        let recorder = DiagRecorder(clock: ManualDiagClock(), isEnabled: true)
        recorder.recordRender(.other)
        recorder.recordRender(.chatDeltas)
        recorder.recordRender(.chatTurnsChanged)
        recorder.recordRender(.turnCard)
        recorder.recordRender(.turnCard)
        recorder.recordRender(.chatDeltas)
        recorder.recordRender(.chatContent)

        let snapshot = recorder.snapshot(reason: .manual, identity: diagTestIdentity)

        XCTAssertEqual(snapshot.renders.map(\.view), [.chatContent, .turnCard, .chatTurnsChanged, .chatDeltas, .other])
        XCTAssertEqual(snapshot.renders.first { $0.view == .turnCard }?.count, 2)
        XCTAssertEqual(snapshot.renders.first { $0.view == .chatDeltas }?.count, 2)
        let json = String(decoding: snapshot.encodedJSON(), as: UTF8.self)
        XCTAssertTrue(json.contains(#""view":"turn_card""#), json)
        XCTAssertTrue(json.contains(#""view":"chat_turns_changed""#), json)
        XCTAssertTrue(json.contains(#""view":"chat_deltas""#), json)
        let decoded = try JSONDecoder().decode(ClientDiagSnapshot.self, from: snapshot.encodedJSON())
        XCTAssertEqual(decoded.renders.map(\.view), [.chatContent, .turnCard, .chatTurnsChanged, .chatDeltas, .other],
                       "chat_deltas decodes as itself, not as other")
    }

    func testASnapshotThatCountedEveryViewStillFitsItsBudget() {
        let recorder = DiagRecorder(clock: ManualDiagClock(), isEnabled: true)
        for view in DiagView.allCases { recorder.recordRender(view) }

        let snapshot = recorder.snapshot(reason: .manual, identity: diagTestIdentity)

        XCTAssertEqual(snapshot.renders.map(\.view), DiagView.allCases)
        XCTAssertLessThanOrEqual(snapshot.encodedJSON().count, ClientDiagSnapshot.maxEncodedBytes)
    }

    // MARK: - The layout is built off the main actor (stage 2)

    /// What the one-at-a-time reference ends with: the snapshot, then each frame with the window closed.
    private func referenceTurns(snapshotIds: [String], frames: [String]) async -> [DaemonTurn] {
        let reference = makeRig()
        reference.store.open()
        await deliverClosingTheWindow(snapshot(snapshotIds), reference)
        for frame in frames { await deliverClosingTheWindow(frame, reference) }
        return reference.store.turns
    }

    /// A new turn that gets thirty blocks and completes: a burst in one window.
    private func burst(of turnId: String = "t2", blocks: Int = 30, prefix: String = "b") -> [String] {
        [started(turnId)] + (0..<blocks).map { said(turnId, "\(prefix)\($0)") } + [ChatFrames.turnCompleted(turnId: turnId)]
    }

    private func freshLayoutTurns(_ store: HostedChatStore) -> [HostedChatLayout.Turn] {
        HostedChatLayout(turns: store.turns, host: "studio").turns
    }

    func testAThirtyDeltaBurstStartsOneLayoutBuildAndPublishesNothingUntilItIsDelivered() async {
        let manual = ManualLayoutExecutor()
        let rig = makeRig(layoutExecutor: manual.executor)
        rig.store.open()
        await deliver(snapshot(["t1"]), rig)
        XCTAssertEqual(manual.started, 0, "a snapshot is built and published at once, not handed to the executor")
        let shown = rig.store.turns
        let shownLayout = rig.store.layout.turns
        let shownAt = rig.store.lastUpdated
        let version = rig.store.turnsVersion
        let builds = rig.store.layoutBuildCount
        let turnBuilds = rig.store.turnLayoutBuildCount

        for frame in burst() {
            rig.clock.advance(0.01)
            await deliver(frame, rig)
        }
        let lastDeltaAt = rig.clock.date
        XCTAssertEqual(manual.started, 0, "no build while the window is open")
        rig.clock.advance(0.05)
        rig.scheduler.fire(delay: window)

        XCTAssertEqual(manual.started, 1, "the whole burst is one build")
        XCTAssertEqual(manual.pending, 1)
        XCTAssertEqual(rig.store.turns, shown, "nothing is published until the build is delivered")
        XCTAssertEqual(rig.store.layout.turns, shownLayout)
        XCTAssertEqual(rig.store.turnsVersion, version)
        XCTAssertEqual(rig.store.lastUpdated, shownAt)

        manual.deliverOldest()

        let expected = await referenceTurns(snapshotIds: ["t1"], frames: burst())
        XCTAssertEqual(rig.store.turns, expected, "ends where applying the frames one at a time ends")
        XCTAssertEqual(rig.store.turns.map(\.id), ["t1", "t2"])
        XCTAssertEqual(rig.store.layout.turns, freshLayoutTurns(rig.store), "the delivered layout is a full build's output")
        XCTAssertEqual(rig.store.turnsVersion, version + 1)
        XCTAssertEqual(rig.store.layoutBuildCount, builds + 1, "one layout build per publish")
        XCTAssertEqual(rig.store.turnLayoutBuildCount, turnBuilds + 1, "only the new turn was built; the first was reused")
        XCTAssertEqual(rig.store.lastUpdated, lastDeltaAt)
        XCTAssertEqual(manual.pending, 0)
    }

    func testAWindowThatClosesWhileABuildIsInFlightStartsNoSecondBuildUntilTheFirstIsDelivered() async {
        let manual = ManualLayoutExecutor()
        let rig = makeRig(layoutExecutor: manual.executor)
        rig.store.open()
        await deliver(snapshot(["t1"]), rig)
        let version = rig.store.turnsVersion
        await deliver(started("t2"), rig)
        await deliver(said("t2", "a"), rig)
        rig.scheduler.fire(delay: window)
        XCTAssertEqual(manual.pending, 1)

        await deliver(said("t2", "b"), rig)
        rig.scheduler.fire(delay: window)
        await deliver(said("t2", "c"), rig)
        rig.scheduler.fire(delay: window)

        XCTAssertEqual(manual.started, 1, "two windows closed while the first build was out: still one build")
        XCTAssertEqual(manual.pending, 1)

        manual.deliverOldest()

        XCTAssertEqual(texts(rig.store.turns[1]), ["a"], "the first delivery shows what the first build was made from")
        XCTAssertEqual(rig.store.turnsVersion, version + 1)
        XCTAssertEqual(manual.started, 2, "exactly one more build starts right after the delivery")
        XCTAssertEqual(manual.pending, 1)

        manual.deliverOldest()

        XCTAssertEqual(texts(rig.store.turns[1]), ["a", "b", "c"], "after it the store shows the newest state")
        XCTAssertEqual(rig.store.turnsVersion, version + 2)
        XCTAssertEqual(rig.store.layout.turns, freshLayoutTurns(rig.store))
        XCTAssertEqual(manual.started, 2)
        XCTAssertEqual(manual.pending, 0, "and nothing more is built")
    }

    func testADeliveredBuildWithNothingNewBehindItStartsNoMoreBuilds() async {
        let manual = ManualLayoutExecutor()
        let rig = makeRig(layoutExecutor: manual.executor)
        rig.store.open()
        await deliver(snapshot(["t1"]), rig)
        await deliver(said("t1", "a"), rig)
        rig.scheduler.fire(delay: window)

        manual.deliverOldest()
        rig.scheduler.fire(delay: window)

        XCTAssertEqual(manual.started, 1)
        XCTAssertEqual(texts(rig.store.turns[0]), ["hi t1", "a"])
    }

    func testAStaleBuildNeverOverwritesANewerSnapshot() async {
        let manual = ManualLayoutExecutor()
        let rig = makeRig(layoutExecutor: manual.executor)
        rig.store.open()
        await deliver(snapshot(["t1"]), rig)
        for frame in burst() { await deliver(frame, rig) }
        rig.scheduler.fire(delay: window)
        XCTAssertEqual(manual.pending, 1, "sanity: a build is in flight")
        let before = rig.store.turnsVersion

        rig.clock.advance(1)
        await deliver(snapshot(["s1", "s2"]), rig)

        XCTAssertEqual(rig.store.turns.map(\.id), ["s1", "s2"], "a snapshot publishes at once")
        XCTAssertEqual(rig.store.layout.turns.map(\.turn.id), ["s1", "s2"])
        XCTAssertEqual(rig.store.turnsVersion, before + 1)
        let snapshotTurns = rig.store.turns
        let snapshotLayout = rig.store.layout.turns
        let snapshotAt = rig.store.lastUpdated
        let builds = rig.store.layoutBuildCount

        rig.clock.advance(1)
        manual.deliverOldest()

        XCTAssertEqual(rig.store.turns, snapshotTurns, "the stale build is discarded")
        XCTAssertEqual(rig.store.layout.turns, snapshotLayout)
        XCTAssertEqual(rig.store.turnsVersion, before + 1, "and publishes nothing")
        XCTAssertEqual(rig.store.lastUpdated, snapshotAt)
        XCTAssertEqual(rig.store.layoutBuildCount, builds)
        XCTAssertEqual(manual.pending, 0)
    }

    func testADeltaAfterASnapshotThatDiscardedABuildStillReachesTheChat() async {
        let manual = ManualLayoutExecutor()
        let rig = makeRig(layoutExecutor: manual.executor)
        rig.store.open()
        await deliver(snapshot(["t1"]), rig)
        await deliver(started("t2"), rig)
        rig.scheduler.fire(delay: window)
        XCTAssertEqual(manual.pending, 1, "sanity: a build is in flight")

        await deliver(snapshot(["s1", "s2"]), rig)
        await deliver(started("s3"), rig)
        rig.scheduler.fire(delay: window)
        manual.deliverAll()

        XCTAssertEqual(rig.store.turns.map(\.id), ["s1", "s2", "s3"], "the stale build is dropped, the newer one shows")
        XCTAssertEqual(rig.store.layout.turns, freshLayoutTurns(rig.store))
        XCTAssertEqual(manual.pending, 0)
    }

    func testASnapshotMidBurstWinsAndTheDeltasAfterItPublishOnTheNextWindow() async {
        let manual = ManualLayoutExecutor()
        let rig = makeRig(layoutExecutor: manual.executor)
        rig.store.open()
        await deliver(snapshot(["t1"]), rig)
        await deliver(started("t2"), rig)
        await deliver(said("t2", "before the snapshot"), rig)
        rig.clock.advance(1)

        await deliver(snapshot(["s1", "s2"]), rig)

        XCTAssertEqual(rig.store.turns.map(\.id), ["s1", "s2"])
        XCTAssertEqual(rig.store.layout.turns.map(\.turn.id), ["s1", "s2"])
        XCTAssertEqual(rig.store.lastUpdated, rig.clock.date)
        XCTAssertFalse(rig.scheduler.pendingDelays.contains(window), "the pending flush is cancelled")
        rig.scheduler.fire(delay: window)
        XCTAssertEqual(manual.started, 0, "no build for the deltas the snapshot replaced")
        XCTAssertEqual(rig.store.turns.map(\.id), ["s1", "s2"])

        await deliver(started("s3"), rig)
        rig.scheduler.fire(delay: window)
        XCTAssertEqual(manual.started, 1)
        XCTAssertEqual(rig.store.turns.map(\.id), ["s1", "s2"], "held until its build is delivered")
        manual.deliverOldest()

        XCTAssertEqual(rig.store.turns.map(\.id), ["s1", "s2", "s3"])
        XCTAssertEqual(rig.store.layout.turns, freshLayoutTurns(rig.store))
    }

    func testRetiringWhileABuildIsInFlightLeavesTheChatEmptyWhenTheBuildArrives() async {
        let manual = ManualLayoutExecutor()
        let rig = makeRig(layoutExecutor: manual.executor)
        rig.store.open()
        await deliver(snapshot(["t1"]), rig)
        await deliver(said("t1", "secret"), rig)
        rig.scheduler.fire(delay: window)
        XCTAssertEqual(manual.pending, 1, "sanity: a build is in flight")

        rig.store.retire()
        XCTAssertTrue(rig.store.turns.isEmpty)
        XCTAssertTrue(rig.store.layout.turns.isEmpty)
        let version = rig.store.turnsVersion
        manual.deliverOldest()

        XCTAssertTrue(rig.store.turns.isEmpty, "a retired chat never comes back")
        XCTAssertTrue(rig.store.layout.turns.isEmpty)
        XCTAssertNil(rig.store.lastUpdated)
        XCTAssertEqual(rig.store.turnsVersion, version)
    }

    func testAStaysOnHostRefusalWhileABuildIsInFlightLeavesTheChatEmptyWhenTheBuildArrives() async {
        let manual = ManualLayoutExecutor()
        let rig = makeRig(layoutExecutor: manual.executor)
        rig.store.open()
        await deliver(snapshot(["t1"]), rig)
        await deliver(said("t1", "secret"), rig)
        rig.scheduler.fire(delay: window)
        XCTAssertEqual(manual.pending, 1, "sanity: a build is in flight")

        await deliver(ChatFrames.refused(reason: "stays_on_host"), rig)
        XCTAssertEqual(rig.store.phase, .staysOnHost(nil))
        XCTAssertTrue(rig.store.turns.isEmpty)
        let version = rig.store.turnsVersion
        manual.deliverOldest()

        XCTAssertTrue(rig.store.turns.isEmpty, "nothing of a chat that stays on the host is shown after the refusal")
        XCTAssertTrue(rig.store.layout.turns.isEmpty)
        XCTAssertNil(rig.store.lastUpdated)
        XCTAssertEqual(rig.store.turnsVersion, version)
    }

    func testWithTheInlineExecutorABurstPublishesOncePerWindowAndTheLayoutIsAFreshBuild() async {
        let rig = makeRig(layoutExecutor: .inline)
        rig.store.open()
        await deliver(snapshot(["t1"]), rig)
        let builds = rig.store.layoutBuildCount
        var publishes = 0
        var incoherent = 0
        let watch = rig.store.$turns.dropFirst().sink { new in
            publishes += 1
            // The layout is set just before `turns`: whoever sees the new turns sees their layout.
            if rig.store.layout.turns.map(\.turn) != new { incoherent += 1 }
        }
        defer { watch.cancel() }

        for frame in burst() { await deliver(frame, rig) }
        XCTAssertEqual(publishes, 0, "nothing while the window is open")
        rig.scheduler.fire(delay: window)
        XCTAssertEqual(publishes, 1, "at most once per window")
        XCTAssertEqual(rig.store.layout.turns, freshLayoutTurns(rig.store))

        for frame in burst(of: "t3", prefix: "c") { await deliver(frame, rig) }
        rig.scheduler.fire(delay: window)

        XCTAssertEqual(publishes, 2)
        XCTAssertEqual(incoherent, 0, "turns and layout are published together")
        XCTAssertEqual(rig.store.layout.turns, freshLayoutTurns(rig.store))
        XCTAssertEqual(rig.store.layoutBuildCount, builds + 2, "one build per publish")
    }

    /// Yields until `condition` holds or `maxHops` hops passed (a bound, not a timeout): the main actor
    /// runs the detached build's delivery in between. No sleep and no clock.
    private func spin(maxHops: Int = 300_000, until condition: () -> Bool) async -> Bool {
        var hops = 0
        while !condition(), hops < maxHops {
            await Task.yield()
            hops += 1
        }
        return condition()
    }

    func testWithTheDefaultDetachedExecutorABurstPublishesTurnsAndALayoutEqualToAFreshBuild() async {
        // The app's executor (`.background`), not the inline one the other tests use.
        let rig = makeRig(layoutExecutor: .background)
        rig.store.open()
        await deliver(snapshot(["t1"]), rig)
        let firstBurst = burst()
        let secondBurst = burst(of: "t3", prefix: "c")
        let expected = await referenceTurns(snapshotIds: ["t1"], frames: firstBurst + secondBurst)
        var publishes = 0
        var incoherent = 0
        let watch = rig.store.$turns.dropFirst().sink { new in
            publishes += 1
            if rig.store.layout.turns.map(\.turn) != new { incoherent += 1 }
        }
        defer { watch.cancel() }

        for frame in firstBurst { await deliver(frame, rig) }
        XCTAssertEqual(publishes, 0, "nothing while the window is open")
        rig.scheduler.fire(delay: window)
        let firstShown = await spin { rig.store.turns.count == 2 && rig.store.turns.last?.isComplete == true }
        XCTAssertTrue(firstShown, "the detached build was delivered back on the main actor")
        XCTAssertEqual(publishes, 1, "one publish for the whole burst")
        XCTAssertEqual(rig.store.layout.turns, freshLayoutTurns(rig.store))

        for frame in secondBurst { await deliver(frame, rig) }
        rig.scheduler.fire(delay: window)
        let allShown = await spin { rig.store.turns == expected }
        XCTAssertTrue(allShown, "the published turns equal the one-frame-at-a-time reference")
        XCTAssertEqual(publishes, 2, "at most one publish per window")
        XCTAssertEqual(incoherent, 0, "turns and layout are published together")
        XCTAssertEqual(rig.store.layout.turns, freshLayoutTurns(rig.store))
    }

    func testTheLayoutIsAStoredValueSoReadingItNeverBuilds() async {
        let rig = await fiveTurnRig()
        let builds = rig.store.layoutBuildCount
        let turnBuilds = rig.store.turnLayoutBuildCount

        for _ in 0..<5 { _ = rig.store.layout }

        XCTAssertEqual(rig.store.layoutBuildCount, builds)
        XCTAssertEqual(rig.store.turnLayoutBuildCount, turnBuilds)
        XCTAssertEqual(rig.store.layout.turns.map(\.turn), rig.store.turns, "the snapshot's layout was ready when it was published")
        XCTAssertEqual(builds, 1, "one publish, one build")
        XCTAssertEqual(turnBuilds, 5)
    }

    func testAnEmptyChatHasAnEmptyLayoutAndRetiringEmptiesIt() async {
        let rig = makeRig()
        rig.store.open()
        XCTAssertTrue(rig.store.layout.turns.isEmpty)
        await deliver(snapshot(["t1", "t2"]), rig)
        XCTAssertEqual(rig.store.layout.turns.count, 2)

        rig.store.retire()

        XCTAssertTrue(rig.store.layout.turns.isEmpty)
    }

    // MARK: - Rows stay equal while the last turn streams (stage 2)

    private func turnJSON(_ id: String, input: String = "hi", blocks: [String] = [], complete: Bool = true,
                          origin: String? = nil) -> String {
        let originPart = origin.map { #","origin":\#($0)"# } ?? ""
        return #"{"id":"\#(id)","user_input":"\#(input)","blocks":[\#(blocks.joined(separator: ","))],"is_complete":\#(complete)\#(originPart)}"#
    }

    private func noticeOrigin(job: String, state: String) -> String {
        #"{"type":"mother_job_notice","items":[{"job_id":"\#(job)","title":"Job \#(job)","state":"\#(state)"}]}"#
    }

    private func askBlock(toolUseId: String) -> String {
        #"{"kind":"ask_question","question":"Which database?","header":"DB","options":[{"label":"SQLite","description":"one file"}],"multi_select":false,"tool_use_id":"\#(toolUseId)"}"#
    }

    private func questionState(turnId: String, blockIndex: Int, toolUseId: String) -> String {
        #"{"type":"session_question_state","tag":"cody-1","host":"studio","tool_use_id":"\#(toolUseId)","turn_id":"\#(turnId)","block_index":\#(blockIndex),"state":{"kind":"open","answerable":true}}"#
    }

    /// What one row of the list is drawn from, for every turn but the last.
    private func rowInputs(_ store: HostedChatStore) -> (layout: [HostedChatLayout.Turn], questions: [HostedTurnQuestions],
                                                         roles: [NoticeRuns.Role]) {
        let turns = store.layout.turns
        let roles = NoticeRuns.roles(for: turns)
        let others = Array(turns.indices.dropLast())
        return (others.map { turns[$0] },
                others.map { i in
                    HostedTurnQuestions(keys: turns[i].questionKeys, states: store.questionStates, progress: [:],
                                        canAnswer: true, unlocking: false, inFlight: { _ in false })
                },
                others.map { roles[$0] })
    }

    func testStreamingIntoTheLastTurnLeavesEveryOtherRowsLayoutQuestionsAndNoticeRoleEqual() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: [
            turnJSON("t1", blocks: [ChatFrames.text("one")]),
            turnJSON("t2", blocks: [ChatFrames.text("pick one"), askBlock(toolUseId: "toolu_q1")]),
            turnJSON("t3", input: "", origin: noticeOrigin(job: "a", state: "running")),
            turnJSON("t4", input: "", origin: noticeOrigin(job: "a", state: "succeeded")),
            turnJSON("t5", blocks: [ChatFrames.text("five")]),
            turnJSON("t6", blocks: [ChatFrames.text("six")], complete: false),
        ]), rig)
        await deliver(questionState(turnId: "t2", blockIndex: 1, toolUseId: "toolu_q1"), rig)
        let key = QuestionKey(toolUseId: "toolu_q1", turnId: "t2", blockIndex: 1)
        let before = rowInputs(rig.store)
        let roles = NoticeRuns.roles(for: rig.store.layout.turns)
        XCTAssertEqual(rig.store.layout.turns[1].questionKeys, [key], "sanity: the question card is keyed by its place")
        XCTAssertEqual(rig.store.questionStates[key], .open(answerable: true), "sanity: its state arrived")
        XCTAssertEqual(roles[2], .hidden, "sanity: two notices for one job collapse into the last")
        guard case .card = roles[3] else { return XCTFail("sanity: the last notice of the run draws the card") }
        XCTAssertEqual(before.layout.count, 5)

        for round in 0..<4 {
            let builds = rig.store.turnLayoutBuildCount
            let version = rig.store.turnsVersion
            for n in 0..<5 { await deliver(said("t6", "round \(round) line \(n)"), rig) }
            rig.scheduler.fire(delay: window)

            let after = rowInputs(rig.store)
            XCTAssertEqual(after.layout, before.layout, "round \(round): layout values of the turns before the last")
            XCTAssertEqual(after.questions, before.questions, "round \(round): their question state")
            XCTAssertEqual(after.roles, before.roles, "round \(round): their notice roles")
            XCTAssertEqual(rig.store.turnLayoutBuildCount, builds + 1, "round \(round): one turn built per publish")
            XCTAssertEqual(rig.store.turnsVersion, version + 1)
            XCTAssertEqual(texts(rig.store.turns[5]).count, 1 + 5 * (round + 1), "round \(round): the last turn did grow")
        }
        XCTAssertEqual(rig.store.layout.turns, freshLayoutTurns(rig.store))
    }

    func testAStreamingBackgroundSubagentChangesOnlyItsOwnRowAndTheLastTurn() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: [
            ChatFrames.turn("t1", blocks: [ChatFrames.text("Running Perri"), agentCallJSON("ag1"),
                                           ChatFrames.toolResult(id: "ag1", content: "Async agent launched successfully.")]),
            ChatFrames.turn("t2", blocks: [ChatFrames.text("Understood.")]),
            ChatFrames.turn("t3", blocks: [ChatFrames.text("later")]),
            ChatFrames.turn("t4", blocks: [ChatFrames.text("now")], complete: false),
        ]), rig)
        var previous = rig.store.layout.turns
        XCTAssertEqual(agents(previous[0]).first?.state, .runningInBackground, "sanity: the launch ack leaves it running")

        for n in 0..<4 {
            let builds = rig.store.turnLayoutBuildCount
            let late = #"{"kind":"text","text":"finding \#(n)","parent_tool_use_id":"ag1"}"#
            await deliver(ChatFrames.blockAppended(turnId: "t4", block: late), rig)
            rig.scheduler.fire(delay: window)
            let layout = rig.store.layout.turns

            XCTAssertEqual(layout.count, 4)
            for i in [1, 2] { XCTAssertEqual(layout[i], previous[i], "publish \(n): turn t\(i + 1) is untouched") }
            // t1: everything but the agent row is the value it was.
            XCTAssertEqual(layout[0].items.count, previous[0].items.count)
            for (i, item) in layout[0].items.enumerated() {
                if case .agent = item { continue }
                XCTAssertEqual(item, previous[0].items[i], "publish \(n): t1 item \(i) that is not the agent row")
            }
            XCTAssertEqual(agents(layout[0]).map(\.key), agents(previous[0]).map(\.key))
            XCTAssertNotEqual(agents(layout[0]), agents(previous[0]), "publish \(n): the agent row took the new text")
            let expectedEntries: [HostedSubagentRow.Entry] = (0...n).map { .text("finding \($0)") }
            XCTAssertEqual(agents(layout[0]).first?.entries, expectedEntries)
            XCTAssertEqual(layout[0].ownBlockCount, previous[0].ownBlockCount, "the agent's progress is not new content")
            XCTAssertEqual(layout[0].plainItems.count, previous[0].plainItems.count)
            for (i, item) in layout[0].plainItems.enumerated() {
                if case .agent = item { continue }
                XCTAssertEqual(item, previous[0].plainItems[i], "publish \(n): t1 plain item \(i) that is not the agent row")
            }
            XCTAssertEqual(layout[3].ownBlockCount, previous[3].ownBlockCount, "nor in the turn it arrived in")
            XCTAssertEqual(rig.store.turnLayoutBuildCount, builds + 2, "publish \(n): the call's turn and the arrival turn only")
            XCTAssertEqual(layout, HostedChatLayout(turns: rig.store.turns, host: "studio").turns)
            previous = layout
        }
    }

    func testANewAgentCallInTheLastTurnBuildsOnlyThatTurn() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: [
            ChatFrames.turn("t1", blocks: [agentCallJSON("ag1"),
                                           ChatFrames.toolResult(id: "ag1", content: "Async agent launched successfully.")]),
            ChatFrames.turn("t2", blocks: [ChatFrames.text("two")]),
            ChatFrames.turn("t3", blocks: [ChatFrames.text("three")]),
            ChatFrames.turn("t4", blocks: [ChatFrames.text("four")], complete: false),
        ]), rig)
        let before = rig.store.layout.turns
        let builds = rig.store.turnLayoutBuildCount

        await deliver(ChatFrames.blockAppended(turnId: "t4", block: agentCallJSON("ag2")), rig)
        rig.scheduler.fire(delay: window)

        XCTAssertEqual(rig.store.turnLayoutBuildCount, builds + 1, "only the turn that got the call is built")
        let after = rig.store.layout.turns
        XCTAssertEqual(Array(after.prefix(3)), Array(before.prefix(3)))
        XCTAssertEqual(agents(after[3]).map(\.key), ["ag2"], "sanity: the new call is a row")
        XCTAssertEqual(after, freshLayoutTurns(rig.store))
    }

    func testATaskWakeTurnArrivingBuildsOnlyItselfAndTheTurnOfTheAgentItFinishes() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: [
            ChatFrames.turn("t1", blocks: [agentCallJSON("ag1"),
                                           ChatFrames.toolResult(id: "ag1", content: "Async agent launched successfully.")]),
            ChatFrames.turn("t2", blocks: [ChatFrames.text("two")]),
            ChatFrames.turn("t3", blocks: [ChatFrames.text("three")]),
        ]), rig)
        let before = rig.store.layout.turns
        let builds = rig.store.turnLayoutBuildCount
        XCTAssertEqual(agents(before[0]).first?.state, .runningInBackground, "sanity")
        let wake = #"""
        {"id":"t4","user_input":"Agent finished","timestamp":null,"blocks":[],"is_complete":true,
         "origin":{"type":"task_wake","items":[{"task_id":"a7k2m9x1a","tool_use_id":"ag1","kind":"agent",
         "outcome":"completed","description":"Review PR 696"}]}}
        """#

        await deliver(ChatFrames.turnStarted(turn: wake), rig)
        rig.scheduler.fire(delay: window)

        XCTAssertEqual(rig.store.turnLayoutBuildCount, builds + 2, "the wake turn, and the Agent's own turn that it finishes")
        let after = rig.store.layout.turns
        XCTAssertEqual(agents(after[0]).first?.state, .finished)
        XCTAssertEqual(Array(after[1...2]), Array(before[1...2]), "the turns between are not built again")
        XCTAssertEqual(after, freshLayoutTurns(rig.store))
    }

    // MARK: - chat_deltas (stage 2)

    private func deltasCounted(_ diag: DiagRecorder) -> UInt32? {
        diag.snapshot(reason: .manual, identity: diagTestIdentity).renders.first { $0.view == .chatDeltas }?.count
    }

    func testEachAppliedTurnDeltaIsCountedAsChatDeltasWhateverTheNumberOfPublishes() async {
        let diag = DiagRecorder(clock: ManualDiagClock(), isEnabled: true)
        let rig = makeRig(diag: diag)
        rig.store.open()

        await deliver(said("t1", "before the snapshot"), rig)
        XCTAssertNil(deltasCounted(diag), "a delta before the snapshot is not applied")

        await deliver(snapshot(["t1"]), rig)
        XCTAssertNil(deltasCounted(diag), "a snapshot is not a delta")

        await deliver(started("t2"), rig)
        for n in 0..<9 { await deliver(said("t2", "b\(n)"), rig) }
        await deliver(ChatFrames.turnCompleted(turnId: "t2"), rig)
        XCTAssertEqual(deltasCounted(diag), 11, "eleven deltas applied, none published yet")

        rig.scheduler.fire(delay: window)
        XCTAssertEqual(deltasCounted(diag), 11, "publishing does not count a delta")

        await deliver(said("t2", "more"), rig)
        rig.scheduler.fire(delay: window)
        await deliver(said("t2", "and more"), rig)
        await deliver(said("t2", "and again"), rig)
        rig.scheduler.fire(delay: window)
        XCTAssertEqual(deltasCounted(diag), 14, "three more deltas over two more publishes")
    }

    func testADeltaForAnotherChatOrAnotherHostOrAnOriginFrameIsNotCounted() async {
        let diag = DiagRecorder(clock: ManualDiagClock(), isEnabled: true)
        let rig = makeRig(diag: diag)
        rig.store.open()
        await deliver(snapshot(["t1"]), rig)

        await deliver(ChatFrames.blockAppended(tag: "other-1", turnId: "t1", block: ChatFrames.text("x")), rig)
        await deliver(ChatFrames.blockAppended(host: "kobe", turnId: "t1", block: ChatFrames.text("x")), rig)
        await deliver(ChatFrames.turnStarted(tag: "other-1", turn: ChatFrames.turn("tx", complete: false)), rig)
        await deliver(ChatFrames.origin(turnId: "t1", command: "/compact"), rig)
        XCTAssertNil(deltasCounted(diag))

        await deliver(said("t1", "ours"), rig)
        XCTAssertEqual(deltasCounted(diag), 1)
    }

    // MARK: - The reply rendering cache (stage 2)

    func testTheReplyCacheHoldsAtLeastAWholeTurnsOfBlocks() {
        XCTAssertGreaterThanOrEqual(ReplyRenderingCache.defaultCapacity, HostedChatStore.maxBlocksPerTurn)
    }

    func testACacheOfTheDefaultCapacityRendersEachOfFourHundredTextsOnceHoweverOftenTheyAreAsked() {
        var rendered = 0
        let cache = ReplyRenderingCache(render: { text in
            rendered += 1
            return ReplyMarkdown.render(text)
        })
        let texts = (0..<400).map { "reply number \($0) with **bold** text" }

        for text in texts { _ = cache.rendering(for: text) }
        XCTAssertEqual(rendered, 400)
        for text in texts { _ = cache.rendering(for: text) }

        XCTAssertEqual(rendered, 400, "a second pass over the same replies is all hits")
    }
}

// MARK: - A layout executor the test drives

/// Queues each build the store hands over; the test delivers them when it likes, as the background
/// would, so a build can be in flight while other frames arrive.
@MainActor
private final class ManualLayoutExecutor {
    private struct Job {
        let build: @Sendable () -> HostedChatLayout
        let deliver: @MainActor @Sendable (HostedChatLayout) -> Void
    }

    private var jobs: [Job] = []
    /// How many builds the store has handed over so far.
    private(set) var started = 0
    /// How many of them have not been delivered.
    var pending: Int { jobs.count }

    var executor: HostedChatLayoutExecutor {
        HostedChatLayoutExecutor { [self] build, deliver in
            started += 1
            jobs.append(Job(build: build, deliver: deliver))
        }
    }

    /// Builds the oldest queued layout and delivers it to the store.
    func deliverOldest() {
        guard !jobs.isEmpty else { return }
        let job = jobs.removeFirst()
        job.deliver(job.build())
    }

    /// Delivers builds, oldest first, including any the deliveries start, until none is left.
    func deliverAll() {
        var guardCount = 0
        while !jobs.isEmpty, guardCount < 20 {
            deliverOldest()
            guardCount += 1
        }
    }
}
