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
//   * a subagent's tool prompt is never inside the collapsed row.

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
        if finished { late += [done("r1", under: "ag1"), final("ag1")] }
        let t2 = turn("t2", "tbh I just need a way to see the screen", late + [.text("Understood.")])
        return [t1, t2]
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

    func testTheFinalResultFinishesTheGroupInPlace() {
        let l = layout(backgroundStream(finished: true))
        XCTAssertEqual(agents(l.turns[0])[0].state, .finished)
        XCTAssertEqual(agents(l.turns[0])[0].stateLine, "finished · 2 steps")
        XCTAssertEqual(texts(l.turns[1]), ["Understood."])
    }

    func testAFailedAgentSaysFailed() {
        var turns = backgroundStream(finished: true)
        let t2 = turns[1]
        var blocks = t2.blocks
        blocks[blocks.count - 2] = final("ag1", error: true)
        turns[1] = turn("t2", "m", blocks)
        XCTAssertEqual(agents(layout(turns).turns[0])[0].state, .failed)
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

    // MARK: - A subagent's prompt

    func testASubagentsToolPromptNamesTheAgentAndIsNotInsideTheRow() {
        let t1 = turn("t1", "go", [agentCall("ag", background: true), ack("ag"), summary])
        let t2 = turn("t2", "hm", [call("e1", "Edit", "Edit a.swift", under: "ag", target: "a.swift")], complete: false)
        let l = layout([t1, t2])
        XCTAssertEqual(l.agentAsking(tool: "Edit", target: "a.swift"), "perri · Review PR 696")
        XCTAssertNil(l.agentAsking(tool: "Bash", target: "x"), "no such running call: nothing is claimed")
    }

    func testAPromptTheMainAgentCouldHaveAskedIsNotAttributedToASubagent() {
        let t1 = turn("t1", "go", [agentCall("ag", background: true), ack("ag"),
                                   .toolCall(toolName: "Edit", inputSummary: "a", inputFull: "a",
                                             meta: DaemonToolMeta(toolUseId: "own", target: "a.swift"))],
                      complete: false)
        let t2 = turn("t2", "hm", [call("e1", "Edit", "a", under: "ag", target: "a.swift")], complete: false)
        XCTAssertNil(layout([t1, t2]).agentAsking(tool: "Edit", target: "a.swift"))
    }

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
