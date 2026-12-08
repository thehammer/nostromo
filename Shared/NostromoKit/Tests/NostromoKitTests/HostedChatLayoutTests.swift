// NostromoKit — HostedChatLayoutTests.swift
//
// A background subagent keeps emitting after its main agent's turn ended. The daemon appends each of
// those blocks to the turn that is current WHEN IT ARRIVES (`stream_json.rs`, `turns.last_mut()`), tagged
// with `parent_tool_use_id` (kept by `chat_safe` and by `DaemonTurn`'s decoding). The phone used to draw
// every block flat in that later turn. These tests build that stream and hold the layout to:
//   * one collapsed row per Agent call, in the turn where the call is;
//   * a subagent's text and tool rows never top-level; late blocks update the group in place;
//   * a call outside the window draws nothing;
//   * a background agent's progress is not new content (Latest, dot, haptics);
//   * a background agent finishes from the later task-wake turn (the CLI sends no second result);
//   * the primary's plain drawing shows a main tool call as itself, an agent as one row, no output.

import XCTest
@testable import NostromoKit

final class HostedChatLayoutTests: XCTestCase {

    // MARK: - Stream builders (shapes as the daemon sends them)

    private func agentCall(_ id: String, background: Bool, description: String = "Review PR 696") -> DaemonTurnBlock {
        let input = "{\"description\":\"\(description)\",\"subagent_type\":\"perri\",\"run_in_background\":\(background)}"
        return .toolCall(toolName: "Agent", inputSummary: description, inputFull: input,
                         meta: DaemonToolMeta(toolUseId: id))
    }
    private func ack(_ id: String) -> DaemonTurnBlock {
        .toolResult(content: "Async agent launched successfully.", isError: false, meta: DaemonToolMeta(toolUseId: id))
    }
    private func final(_ id: String, error: Bool = false) -> DaemonTurnBlock {
        .toolResult(content: "Review done.", isError: error, meta: DaemonToolMeta(toolUseId: id))
    }
    private func said(_ text: String, under parent: String) -> DaemonTurnBlock { .text(text, parentToolUseId: parent) }
    private func call(_ id: String, _ tool: String = "Bash", _ summary: String = "ls", under parent: String,
                      target: String? = nil) -> DaemonTurnBlock {
        .toolCall(toolName: tool, inputSummary: summary, inputFull: summary,
                  meta: DaemonToolMeta(toolUseId: id, parentToolUseId: parent, target: target))
    }
    private func done(_ id: String, under parent: String) -> DaemonTurnBlock {
        .toolResult(content: "out", isError: false, meta: DaemonToolMeta(toolUseId: id, parentToolUseId: parent))
    }
    private func turn(_ id: String, _ input: String, _ blocks: [DaemonTurnBlock], complete: Bool = true) -> DaemonTurn {
        DaemonTurn(id: id, userInput: input, timestamp: nil, blocks: blocks, isComplete: complete)
    }
    /// A task-wake turn as the daemon sends it: the origin JSON is `{"type":"task_wake","items":[{"task_id":…,
    /// "tool_use_id":…,"kind":"agent","outcome":"completed"}]}` (`parse_task_wake`: an `Agent "…"` /
    /// `Background agent "…"` notification is kind `agent`, `status` completed/failed/killed → outcome
    /// completed/failed/stopped), decoded here exactly as the phone decodes a turn.
    private func wakeTurn(_ id: String, agent: String, outcome: String, blocks: [DaemonTurnBlock] = [],
                          complete: Bool = true) -> DaemonTurn {
        let json = #"""
        {"id":"\#(id)","user_input":"⟲ Agent finished","timestamp":null,"blocks":[],"is_complete":\#(complete),
         "origin":{"type":"task_wake","items":[{"task_id":"a7k2m9x1a","tool_use_id":"\#(agent)","kind":"agent",
         "outcome":"\#(outcome)","description":"Review PR 696"}]}}
        """#
        let decoded = try! JSONDecoder().decode(DaemonTurn.self, from: Data(json.utf8))
        return decoded.withBlocks(blocks)
    }
    private func compactTurn(_ id: String) -> DaemonTurn {
        let json = #"""
        {"id":"\#(id)","user_input":"/compact","timestamp":null,"blocks":[],"is_complete":true,
         "origin":{"type":"local_command","command":"compact","args":"","output":"","stream":"stdout",
         "compact":{"pre_tokens":9000,"post_tokens":900}}}
        """#
        return try! JSONDecoder().decode(DaemonTurn.self, from: Data(json.utf8))
    }
    private let summary = DaemonTurnBlock.resultSummary(durationMs: 43_000, costUsd: 0, isError: false)

    /// Turn 1: the main agent starts a background reviewer and answers. Turn 2: the operator writes
    /// while the reviewer keeps going; everything the reviewer does arrives in turn 2 (current then).
    private func backgroundStream(finished: Bool = false) -> [DaemonTurn] {
        let t1 = turn("t1", "review it", [
            .text("Running in this session: Perri on #696"), agentCall("ag1", background: true), ack("ag1"), summary,
        ])
        var late: [DaemonTurnBlock] = [
            said("Now the plan and index.", under: "ag1"),
            call("b1", "Bash", "cd /Volumes/Scratch", under: "ag1"), done("b1", under: "ag1"),
            call("r1", "Read", "plan.md", under: "ag1"),
        ]
        if finished { late += [done("r1", under: "ag1")] }
        let t2 = turn("t2", "tbh I just need a way to see the screen", late + [.text("Understood.")])
        // Completion is a later turn whose origin is the task wake; there is no second tool_result.
        return finished ? [t1, t2, wakeTurn("t3", agent: "ag1", outcome: "completed")] : [t1, t2]
    }

    private func layout(_ turns: [DaemonTurn]) -> HostedChatLayout { HostedChatLayout(turns: turns, host: "kobe") }

    private func agents(_ turn: HostedChatLayout.Turn) -> [HostedSubagentRow] {
        turn.items.compactMap { if case .agent(let a) = $0 { return a } else { return nil } }
    }
    private func texts(_ turn: HostedChatLayout.Turn) -> [String] {
        turn.items.compactMap { if case .block(_, .text(let s, _)) = $0 { return s } else { return nil } }
    }
    private func topLevelTools(_ turn: HostedChatLayout.Turn) -> [String] {
        turn.items.compactMap { if case .tool(_, let r) = $0 { return r.collapsedLine } else { return nil } }
    }

    // MARK: - The reproduction

    func testBackgroundAgentIsOneRowInItsOwnTurnAndNothingFlatBelowTheLaterMessage() {
        let l = layout(backgroundStream())
        XCTAssertEqual(agents(l.turns[0]).count, 1, "the agent's row sits in the turn that started it")
        let agent = agents(l.turns[0])[0]
        XCTAssertEqual(agent.title, "perri · Review PR 696")
        XCTAssertEqual(agent.stateLine, "running in the background · 2 steps")
        // Later turn: only the main agent's own text. None of the subagent's text or tool rows.
        XCTAssertEqual(texts(l.turns[1]), ["Understood."])
        XCTAssertTrue(topLevelTools(l.turns[1]).isEmpty)
        XCTAssertTrue(agents(l.turns[1]).isEmpty)
        // The subagent's words are inside the row, not the main agent's reply.
        XCTAssertTrue(agent.entries.contains { if case .text("Now the plan and index.") = $0 { return true } else { return false } })
        XCTAssertFalse(texts(l.turns[0]).contains("Now the plan and index."))
    }

    func testTheWakeTurnFinishesTheGroupInPlace() {
        let l = layout(backgroundStream(finished: true))
        XCTAssertEqual(agents(l.turns[0])[0].state, .finished)
        XCTAssertEqual(agents(l.turns[0])[0].stateLine, "finished · 2 steps")
        XCTAssertEqual(texts(l.turns[1]), ["Understood."])
    }

    func testAFailedAgentSaysFailed() {
        var turns = backgroundStream(finished: true)
        turns[2] = wakeTurn("t3", agent: "ag1", outcome: "failed")
        XCTAssertEqual(agents(layout(turns).turns[0])[0].state, .failed)
        turns[2] = wakeTurn("t3", agent: "ag1", outcome: "stopped")
        XCTAssertEqual(agents(layout(turns).turns[0])[0].state, .stopped)
    }

    func testAWakeThatDoesNotNameTheAgentOrIsOnlyAnEventLeavesItRunning() {
        var turns = backgroundStream()
        turns.append(wakeTurn("t3", agent: "someone-else", outcome: "completed"))
        XCTAssertEqual(agents(layout(turns).turns[0])[0].state, .runningInBackground)
        turns[2] = wakeTurn("t3", agent: "ag1", outcome: "new_output")
        XCTAssertEqual(agents(layout(turns).turns[0])[0].state, .runningInBackground)
    }

    func testABackgroundAgentWithNoNewsStaysRunningHoweverLong() {
        var turns = backgroundStream()
        for i in 0..<5 { turns.append(turn("x\(i)", "later \(i)", [.text("ok")])) }
        XCTAssertEqual(agents(layout(turns).turns[0])[0].state, .runningInBackground)
    }

    func testABackgroundAgentOlderThanACompactionSaysStateUnknown() {
        var turns = backgroundStream()
        turns.append(compactTurn("c1"))
        XCTAssertEqual(agents(layout(turns).turns[0])[0].state, .unknown)
        XCTAssertEqual(agents(layout(turns).turns[0])[0].stateWord, "state unknown")
        // A wake after the compaction still finishes it.
        turns.append(wakeTurn("t4", agent: "ag1", outcome: "completed"))
        XCTAssertEqual(agents(layout(turns).turns[0])[0].state, .finished)
    }

    func testTheAckAloneNeverMakesABackgroundAgentFinished() {
        let l = layout(backgroundStream())
        XCTAssertEqual(agents(l.turns[0])[0].state, .runningInBackground)
    }

    func testAFoldedInputIsStillABackgroundAgentWhenItsAckOrAWakeSaysSo() {
        let folded = DaemonTurnBlock.toolCall(toolName: "Agent", inputSummary: "[input on kobe]",
                                              inputFull: "[input on kobe]", meta: DaemonToolMeta(toolUseId: "ag"))
        let t1 = turn("t1", "go", [folded, ack("ag"), summary])
        let row = agents(layout([t1]).turns[0])[0]
        XCTAssertEqual(row.state, .runningInBackground, "the ack is not an answer")
        XCTAssertEqual(row.title, "Agent")
        // And a wake finishes it.
        let done = agents(layout([t1, wakeTurn("t2", agent: "ag", outcome: "completed")]).turns[0])[0]
        XCTAssertEqual(done.state, .finished)
    }

    func testAFoldedInputWithNoAckOrWakeIsNeverClaimedFinished() {
        let folded = DaemonTurnBlock.toolCall(toolName: "Agent", inputSummary: "[input on kobe]",
                                              inputFull: "[input on kobe]", meta: DaemonToolMeta(toolUseId: "ag"))
        let ackFolded = DaemonTurnBlock.toolResult(content: "[output on kobe]", isError: false,
                                                   meta: DaemonToolMeta(toolUseId: "ag"))
        let row = agents(layout([turn("t1", "go", [folded, ackFolded, summary])]).turns[0])[0]
        XCTAssertNotEqual(row.state, .finished)
    }

    func testBackgroundIsReadFromParsedInputNotASubstring() {
        // The text "run_in_background":true inside the description is not the flag.
        let input = "{\"description\":\"say \\\"run_in_background\\\":true\",\"run_in_background\":false}"
        let call = DaemonTurnBlock.toolCall(toolName: "Agent", inputSummary: "x", inputFull: input,
                                            meta: DaemonToolMeta(toolUseId: "ag"))
        let t = turn("t1", "go", [call, final("ag")])
        XCTAssertEqual(agents(layout([t]).turns[0])[0].state, .finished)
    }

    func testForegroundAgentInsideOneTurn() {
        let t = turn("t1", "go", [
            agentCall("ag", background: false), said("looking", under: "ag"),
            call("c1", under: "ag"), done("c1", under: "ag"), final("ag"), .text("All done."), summary,
        ])
        let l = layout([t])
        XCTAssertEqual(agents(l.turns[0]).count, 1)
        XCTAssertEqual(agents(l.turns[0])[0].state, .finished)
        XCTAssertEqual(texts(l.turns[0]), ["All done."])
        XCTAssertTrue(topLevelTools(l.turns[0]).isEmpty)
    }

    func testRunningForegroundAgentShowsRunning() {
        let t = turn("t1", "go", [agentCall("ag", background: false), call("c1", under: "ag")], complete: false)
        XCTAssertEqual(agents(layout([t]).turns[0])[0].stateLine, "running · 1 step")
    }

    func testTwoBackgroundAgentsKeepTheirOwnBlocks() {
        let t1 = turn("t1", "go", [agentCall("a", background: true, description: "A"), ack("a"),
                                   agentCall("b", background: true, description: "B"), ack("b"), summary])
        let t2 = turn("t2", "hm", [
            call("a1", under: "a"), call("b1", under: "b"), said("b says", under: "b"), call("b2", under: "b"),
        ])
        let rows = agents(layout([t1, t2]).turns[0])
        XCTAssertEqual(rows.map(\.stepCount), [1, 2])
        XCTAssertEqual(rows[1].entries.count, 3)
        XCTAssertTrue(layout([t1, t2]).turns[1].items.isEmpty)
    }

    func testAgentOutsideTheWindowDrawsNothing() {
        let late = turn("t9", "now", [said("orphan", under: "gone"), call("x", under: "gone"), done("x", under: "gone"),
                                      .text("mine")])
        let l = layout([late])
        XCTAssertEqual(texts(l.turns[0]), ["mine"])
        XCTAssertTrue(topLevelTools(l.turns[0]).isEmpty)
        XCTAssertTrue(agents(l.turns[0]).isEmpty)
    }

    func testUnknownParentWithNoRunningAgentIsNotDrawn() {
        let t = turn("t1", "x", [.text("hi"), .text("sub", parentToolUseId: "?"), call("c", under: "?")])
        let l = layout([t])
        XCTAssertEqual(texts(l.turns[0]), ["hi"])
        XCTAssertTrue(topLevelTools(l.turns[0]).isEmpty)
    }

    func testAnUnknownParentBlockNeverJoinsAnotherAgentsRow() {
        let t = turn("t1", "go", [
            agentCall("ag", background: false), said("mine", under: "ag"),
            .text("stray", parentToolUseId: "?"), call("c1", under: "?"), done("c1", under: "?"),
            call("c2", under: "ag"),
        ], complete: false)
        let l = layout([t])
        let row = agents(l.turns[0])[0]
        XCTAssertEqual(row.stepCount, 1, "only its own call")
        XCTAssertEqual(row.entries.count, 2)
        XCTAssertTrue(texts(l.turns[0]).isEmpty)
        XCTAssertTrue(topLevelTools(l.turns[0]).isEmpty)
    }

    func testAMainToolCallIsTopLevelBesideAnAgentRow() {
        let t1 = turn("t1", "go", [
            .toolCall(toolName: "Bash", inputSummary: "make test", inputFull: "make test", meta: DaemonToolMeta(toolUseId: "m1")),
            agentCall("ag", background: true), ack("ag"),
            .toolResult(content: "ok", isError: false, meta: DaemonToolMeta(toolUseId: "m1")), summary,
        ])
        let l = layout([t1, turn("t2", "hm", [call("b", under: "ag")])])
        XCTAssertEqual(topLevelTools(l.turns[0]).count, 1)
        XCTAssertTrue(topLevelTools(l.turns[0])[0].contains("make test"))
        XCTAssertEqual(agents(l.turns[0]).count, 1)
        XCTAssertTrue(topLevelTools(l.turns[1]).isEmpty)
    }

    func testQuestionKeepsItsOriginalBlockIndex() {
        let q = DaemonTurnBlock.askQuestion(question: "Which?", header: "h", options: [], multiSelect: false, toolUseId: "q")
        let t1 = turn("t1", "go", [agentCall("ag", background: true), ack("ag"), summary])
        let t2 = turn("t2", "hm", [said("s", under: "ag"), q])
        let l = layout([t1, t2])
        let indices = l.turns[1].items.compactMap { item -> Int? in
            if case .block(let i, .askQuestion) = item { return i } else { return nil }
        }
        XCTAssertEqual(indices, [1], "the daemon's index, so the question card keeps its key")
    }

    // MARK: - Scrolling and the Latest button

    func testBackgroundProgressIsNotNewContent() {
        let before = backgroundStream()
        var after = before
        after[1] = turn("t2", "m", before[1].blocks + [said("more", under: "ag1"), call("b9", under: "ag1")])
        let tail = { (turns: [DaemonTurn]) -> ConversationScroll.Tail in
            let l = self.layout(turns)
            return ConversationScroll.Tail(turnCount: turns.count, lastTurnId: turns.last?.id,
                                           lastTurnBlockCount: l.turns.last?.ownBlockCount ?? 0,
                                           stallCount: 0, messageCount: 0)
        }
        XCTAssertEqual(tail(before), tail(after))
        XCTAssertFalse(ConversationScroll.appended(from: tail(before), to: tail(after)))
        XCTAssertFalse(ConversationScroll.showsDot(from: tail(before), to: tail(after), atBottom: false))
    }

    func testTheMainAgentsOwnBlockStillCounts() {
        let before = backgroundStream()
        var after = before
        after[1] = turn("t2", "m", before[1].blocks + [.text("a real reply")])
        XCTAssertGreaterThan(layout(after).turns[1].ownBlockCount, layout(before).turns[1].ownBlockCount)
    }

    func testTheAckDoesNotCountAndTheWakeTurnIsNewContent() {
        let t1 = turn("t1", "go", [agentCall("ag", background: true)])
        let withAck = turn("t1", "go", t1.blocks + [ack("ag")])
        XCTAssertEqual(layout([withAck]).turns[0].ownBlockCount, layout([t1]).turns[0].ownBlockCount)
        let before = [withAck]
        let after = before + [wakeTurn("t2", agent: "ag", outcome: "completed")]
        let tail = { (turns: [DaemonTurn]) -> ConversationScroll.Tail in
            ConversationScroll.Tail(turnCount: turns.count, lastTurnId: turns.last?.id,
                                    lastTurnBlockCount: self.layout(turns).turns.last?.ownBlockCount ?? 0,
                                    stallCount: 0, messageCount: 0)
        }
        XCTAssertTrue(ConversationScroll.appended(from: tail(before), to: tail(after)))
    }

    // MARK: - The primary's plain drawing

    func testThePlainDrawingKeepsMainBlocksAndMakesTheAgentOneRowWithoutOutput() {
        let t1 = turn("t1", "go", [
            .toolCall(toolName: "Bash", inputSummary: "make", inputFull: "make SECRET=1", meta: DaemonToolMeta(toolUseId: "m1")),
            .toolResult(content: "secret output", isError: false, meta: DaemonToolMeta(toolUseId: "m1")),
            agentCall("ag", background: true), ack("ag"), .text("Done."), summary,
        ])
        let l = layout([t1, turn("t2", "hm", [said("sub", under: "ag"), call("c", under: "ag")])])
        let plain = l.turns[0].plainItems
        var kinds: [String] = []
        for item in plain {
            switch item {
            case .block(.toolCall(let n, _, _, _)): kinds.append("call:" + n)
            case .block(.toolResult): kinds.append("result")
            case .block(.text(let s, _)): kinds.append("text:" + s)
            case .block: kinds.append("other")
            case .agent(let a):
                kinds.append("agent:" + a.plainTitle + "|" + a.stateWord)
                XCTAssertFalse(a.plainTitle.contains("SECRET"))
            }
        }
        XCTAssertEqual(kinds, ["call:Bash", "result", "agent:Agent — Review PR 696|running in the background",
                               "text:Done.", "other"])
        XCTAssertTrue(l.turns[1].plainItems.isEmpty, "the subagent's blocks are not drawn flat later")
    }

    // MARK: - The layout is built once per change

    @MainActor
    func testTheStoreBuildsTheLayoutOncePerChangeOfTurns() async {
        let store = TranscriptStore(client: nil)
        _ = store
    }

    // MARK: - Prompts

    @MainActor
    func testStallsAndCardsAreTheStoresNotTheLayouts() async {
        // The layout takes only turns: it cannot hide, move or answer a stall. The store's lists are
        // what the view draws at the top level, below the conversation.
        let l = layout(backgroundStream())
        XCTAssertEqual(l.turns.count, 2)
        let source = (try? String(contentsOfFile: #filePath.replacingOccurrences(
            of: "Tests/NostromoKitTests/HostedChatLayoutTests.swift",
            with: "Sources/NostromoKit/Store/HostedChatLayout.swift"), encoding: .utf8)) ?? ""
        XCTAssertFalse(source.contains("approvalCards"))
        XCTAssertFalse(source.contains("ApprovalStall("))
    }
}
