// NostromoKit — ChatReadingTests.swift
//
// The hosted chat's Focus reading of a turn (`HostedChatLayout.Turn.readingRows`): the Mac's Focus rule
// applied to the items the phone draws. What these guard:
//   * activity before the latest message folds into one row per run between boundaries; the latest
//     message, every boundary (ask card, error, note, result chip) and a lone trailing call stay top level;
//     a trailing run of two or more calls is one tool-group fold;
//   * the words of a fold are the Kit's own (`ActivitySummary`, `ToolGroupSummary`); folds start closed,
//     except a stuck group (the turn ended in error with a failure in its last group);
//   * a live turn's trailing fold is live;
//   * a subagent's row is never top level while its Agent call is folded;
//   * the reading is faithful to `FocusPlanner` and never loses, reorders or duplicates an item: when the
//     plan and the drawn items do not line up, the turn is drawn unfolded as one row;
//   * "All activity" (`items`, `plainItems`, `ownBlockCount`) is unchanged by the reading.

import XCTest
@testable import NostromoKit

final class ChatReadingTests: XCTestCase {

    // MARK: - Wire block helpers

    private func text(_ s: String = "words") -> DaemonTurnBlock { .text(s) }
    private func call(_ id: String, _ tool: String = "Bash", _ summary: String = "ls") -> DaemonTurnBlock {
        .toolCall(toolName: tool, inputSummary: summary, inputFull: summary, meta: DaemonToolMeta(toolUseId: id))
    }
    private func result(_ id: String, error: Bool = false) -> DaemonTurnBlock {
        .toolResult(content: error ? "boom" : "out", isError: error, meta: DaemonToolMeta(toolUseId: id))
    }
    private func agentCall(_ id: String) -> DaemonTurnBlock {
        let input = "{\"description\":\"Review\",\"subagent_type\":\"perri\",\"run_in_background\":false}"
        return .toolCall(toolName: "Agent", inputSummary: "Review", inputFull: input, meta: DaemonToolMeta(toolUseId: id))
    }
    private func said(_ s: String, under parent: String) -> DaemonTurnBlock { .text(s, parentToolUseId: parent) }
    private func subCall(_ id: String, under parent: String) -> DaemonTurnBlock {
        .toolCall(toolName: "Bash", inputSummary: "ls", inputFull: "ls",
                  meta: DaemonToolMeta(toolUseId: id, parentToolUseId: parent))
    }
    private func subDone(_ id: String, under parent: String) -> DaemonTurnBlock {
        .toolResult(content: "out", isError: false, meta: DaemonToolMeta(toolUseId: id, parentToolUseId: parent))
    }
    private func ask() -> DaemonTurnBlock {
        .askQuestion(question: "Which one?", header: "Pick", options: [], multiSelect: false)
    }
    private func errorBlock() -> DaemonTurnBlock { .errorMessage("It broke") }
    private func note() -> DaemonTurnBlock { .note(kind: "model_changed", text: "Model changed", ts: nil) }
    private func chip(error: Bool = false, interrupted: Bool = false) -> DaemonTurnBlock {
        .resultSummary(durationMs: 43_000, costUsd: 0, isError: error, interrupted: interrupted)
    }
    private func turn(_ blocks: [DaemonTurnBlock], complete: Bool = true, id: String = "t1") -> DaemonTurn {
        DaemonTurn(id: id, userInput: "do it", timestamp: nil, blocks: blocks, isComplete: complete)
    }
    private func layout(_ turns: [DaemonTurn]) -> HostedChatLayout { HostedChatLayout(turns: turns, host: "kobe") }
    private func built(_ t: DaemonTurn) -> HostedChatLayout.Turn { layout([t]).turns[0] }

    // MARK: - Reading helpers

    private func folds(_ rows: [ChatReading.Row]) -> [ChatReading.Fold] {
        rows.compactMap { if case .fold(let f) = $0.kind { return f } else { return nil } }
    }
    private func topLevel(_ rows: [ChatReading.Row]) -> [String] {
        rows.flatMap { row -> [String] in if case .items(let ids) = row.kind { return ids } else { return [] } }
    }
    private func folded(_ rows: [ChatReading.Row]) -> [String] { folds(rows).flatMap(\.memberIds) }
    private func flattened(_ rows: [ChatReading.Row]) -> [String] {
        rows.flatMap { row -> [String] in
            switch row.kind {
            case .items(let ids): return ids
            case .fold(let f): return f.memberIds
            }
        }
    }

    // MARK: - Fixtures

    private struct Fixture { let name: String; let turn: DaemonTurn }

    /// Every shape the reading has a rule for, complete and open.
    private func fixtures() -> [Fixture] {
        [
            Fixture(name: "mixed", turn: turn([
                text(), call("c1"), result("c1"), call("c2", "Read", "a.txt"), result("c2"), text(), chip()])),
            Fixture(name: "ask between runs", turn: turn([
                text(), call("c1"), result("c1"), call("c2"), result("c2"), ask(),
                call("c3"), result("c3"), call("c4"), result("c4"), text()])),
            Fixture(name: "error", turn: turn([text(), call("c1"), result("c1"), text(), errorBlock()])),
            Fixture(name: "note", turn: turn([text(), call("c1"), result("c1"), text(), note()])),
            Fixture(name: "chip", turn: turn([text(), call("c1"), result("c1"), text(), chip()])),
            Fixture(name: "three calls only", turn: turn([
                call("c1"), result("c1"), call("c2"), result("c2"), call("c3"), result("c3")])),
            Fixture(name: "one call only", turn: turn([call("c1"), result("c1")])),
            Fixture(name: "open, trailing running group", turn: turn([
                text(), call("c1"), result("c1"), call("c2")], complete: false)),
            Fixture(name: "open, text calls text", turn: turn([
                text(), call("c1"), result("c1"), call("c2"), result("c2"), text()], complete: false)),
            Fixture(name: "stuck", turn: turn([
                text(), call("c1"), result("c1"), call("c2"), result("c2", error: true), errorBlock()])),
            Fixture(name: "interrupted", turn: turn([
                text(), call("c1"), result("c1"), call("c2"), result("c2", error: true), errorBlock(),
                chip(interrupted: true)])),
            Fixture(name: "subagent before the reply", turn: turn(subagentBeforeReply())),
            Fixture(name: "subagent after the reply", turn: turn(subagentAfterReply())),
            Fixture(name: "no assistant blocks", turn: turn([])),
        ]
    }

    private func subagentBeforeReply() -> [DaemonTurnBlock] {
        [text("plan"), agentCall("ag1"), said("sub", under: "ag1"), subCall("s1", under: "ag1"),
         subDone("s1", under: "ag1"), result("ag1"), text("answer")]
    }
    private func subagentAfterReply() -> [DaemonTurnBlock] {
        [text("answer"), call("c1"), result("c1"), agentCall("ag1"), said("sub", under: "ag1"),
         subCall("s1", under: "ag1"), subDone("s1", under: "ag1"), result("ag1")]
    }

    private func segment(of t: DaemonTurn, at position: Int = 0) throws -> ActivitySegment {
        let plan = FocusPlanner.plan(blocks: FoldBlock.blocks(from: t.blocks), outcome: FoldOutcome.of(t), turnKey: t.id)
        let activities = plan.compactMap { item -> ActivitySegment? in
            if case .activity(let s) = item { return s } else { return nil }
        }
        return try XCTUnwrap(activities.indices.contains(position) ? activities[position] : nil)
    }

    // MARK: - Activity folds

    func testEarlierMessagesAndCallsFoldIntoOneClosedActivityRowAndTheLatestMessageAndChipStayOut() throws {
        let t = turn([text(), call("c1"), result("c1"), call("c2", "Read", "a.txt"), result("c2"), text(), chip()])
        let rows = built(t).readingRows

        XCTAssertEqual(rows.count, 2)
        let fold = try XCTUnwrap(folds(rows).first)
        XCTAssertEqual(fold.source, .activity)
        XCTAssertEqual(fold.memberIds, ["b0", "tc1", "tc2"])
        XCTAssertFalse(fold.startsOpen)
        XCTAssertFalse(fold.isLive)
        XCTAssertEqual(rows[0].id, "f:\(fold.key)")
        XCTAssertEqual(fold.title, ActivitySummary.plainText(for: try segment(of: t)))
        XCTAssertEqual(fold.accessibilityLabel, ActivitySummary.accessibilityLabel(for: try segment(of: t)))
        XCTAssertEqual(rows[1].kind, .items(["b5", "b6"]))
        XCTAssertEqual(rows[1].id, "i:b5")
    }

    func testAnAskCardBetweenTwoRunsOfToolsStaysTopLevelAndSplitsTheActivityIntoTwoFolds() throws {
        let t = fixtures().first { $0.name == "ask between runs" }!.turn
        let rows = built(t).readingRows

        XCTAssertEqual(rows.count, 4)
        XCTAssertEqual(folds(rows).map(\.source), [.activity, .activity])
        XCTAssertEqual(folds(rows).map(\.memberIds), [["b0", "tc1", "tc2"], ["tc3", "tc4"]])
        XCTAssertEqual(rows[1].kind, .items(["b5"]), "The question card is drawn as itself")
        XCTAssertEqual(rows[3].kind, .items(["b10"]))
        XCTAssertEqual(folds(rows)[0].title, ActivitySummary.plainText(for: try segment(of: t, at: 0)))
        XCTAssertEqual(folds(rows)[1].title, ActivitySummary.plainText(for: try segment(of: t, at: 1)))
    }

    func testAnErrorMessageANoteAndAResultChipAreAlwaysTopLevel() {
        for name in ["error", "note", "chip"] {
            let t = fixtures().first { $0.name == name }!.turn
            let rows = built(t).readingRows
            XCTAssertTrue(topLevel(rows).contains("b4"), "\(name): the block after the reply is drawn as itself")
            XCTAssertFalse(folded(rows).contains("b4"), "\(name): and never folded")
            XCTAssertEqual(rows.last?.kind, .items(["b3", "b4"]), name)
        }
    }

    // MARK: - Tool groups

    func testATurnOfOnlyThreeCallsIsOneClosedToolGroupFold() throws {
        let t = fixtures().first { $0.name == "three calls only" }!.turn
        let rows = built(t).readingRows

        XCTAssertEqual(rows.count, 1)
        let fold = try XCTUnwrap(folds(rows).first)
        XCTAssertEqual(fold.source, .toolGroup)
        XCTAssertEqual(fold.memberIds, ["tc1", "tc2", "tc3"])
        XCTAssertFalse(fold.startsOpen)
        XCTAssertFalse(fold.isLive)
        XCTAssertEqual(fold.failedCount, 0)
    }

    func testATurnOfOneCallDrawsThatCallAsItself() {
        let t = fixtures().first { $0.name == "one call only" }!.turn
        let rows = built(t).readingRows

        XCTAssertEqual(rows.count, 1)
        XCTAssertEqual(rows[0].kind, .items(["tc1"]))
        XCTAssertTrue(folds(rows).isEmpty)
    }

    func testAToolGroupFoldCountsItsFailures() throws {
        let t = turn([call("c1"), result("c1"), call("c2"), result("c2", error: true), call("c3"), result("c3")])
        let fold = try XCTUnwrap(folds(built(t).readingRows).first)

        XCTAssertEqual(fold.source, .toolGroup)
        XCTAssertEqual(fold.failedCount, 1)
    }

    // MARK: - Live turns

    func testAnOpenTurnWithAnUnfinishedCallEndsInALiveRunningToolGroup() throws {
        let t = fixtures().first { $0.name == "open, trailing running group" }!.turn
        let rows = built(t).readingRows

        XCTAssertEqual(rows.count, 2)
        XCTAssertEqual(rows[0].kind, .items(["b0"]))
        let fold = try XCTUnwrap(folds(rows).first)
        XCTAssertEqual(fold.source, .toolGroup)
        XCTAssertTrue(fold.isLive)
        XCTAssertTrue(fold.title.hasPrefix("Running"), fold.title)
        XCTAssertEqual(fold.memberIds, ["tc1", "tc2"])
    }

    func testAnOpenTurnThatSpokeAgainHasALiveActivityFold() throws {
        let t = fixtures().first { $0.name == "open, text calls text" }!.turn
        let rows = built(t).readingRows

        let fold = try XCTUnwrap(folds(rows).first)
        XCTAssertEqual(fold.source, .activity)
        XCTAssertTrue(fold.isLive)
        XCTAssertEqual(fold.memberIds, ["b0", "tc1", "tc2"])
        XCTAssertEqual(rows.last?.kind, .items(["b5"]))
    }

    // MARK: - Stuck

    func testAGroupWhoseLastCallFailedInATurnThatEndedInAnErrorStartsOpen() throws {
        let t = fixtures().first { $0.name == "stuck" }!.turn
        let rows = built(t).readingRows

        let fold = try XCTUnwrap(folds(rows).first)
        XCTAssertEqual(fold.source, .toolGroup)
        XCTAssertEqual(fold.memberIds, ["tc1", "tc2"])
        XCTAssertTrue(fold.startsOpen)
        XCTAssertEqual(fold.failedCount, 1)
        XCTAssertEqual(rows.last?.kind, .items(["b5"]))
    }

    func testTheSameTurnInterruptedByTheOperatorStaysClosed() throws {
        let t = fixtures().first { $0.name == "interrupted" }!.turn
        let fold = try XCTUnwrap(folds(built(t).readingRows).first)

        XCTAssertEqual(fold.source, .toolGroup)
        XCTAssertFalse(fold.startsOpen)
    }

    // MARK: - Subagents

    private func agentId(_ turn: HostedChatLayout.Turn) -> String? {
        turn.items.first { if case .agent = $0 { return true } else { return false } }?.id
    }

    func testASubagentRowBeforeTheFinalReplyIsInsideTheActivityFoldNeverTopLevel() throws {
        let b = built(turn(subagentBeforeReply()))
        let agent = try XCTUnwrap(agentId(b))
        let fold = try XCTUnwrap(folds(b.readingRows).first)

        XCTAssertEqual(fold.source, .activity)
        XCTAssertTrue(fold.memberIds.contains(agent))
        XCTAssertFalse(topLevel(b.readingRows).contains(agent))
        XCTAssertEqual(b.readingRows.last?.kind, .items(["b6"]))
    }

    func testASubagentRowAfterTheFinalReplyIsInsideTheTrailingGroupNeverTopLevel() throws {
        let b = built(turn(subagentAfterReply()))
        let agent = try XCTUnwrap(agentId(b))
        let fold = try XCTUnwrap(folds(b.readingRows).first)

        XCTAssertEqual(fold.source, .toolGroup)
        XCTAssertEqual(fold.memberIds, ["tc1", agent])
        XCTAssertFalse(topLevel(b.readingRows).contains(agent))
    }

    // MARK: - Nothing to read

    func testATurnWithNoAssistantBlocksHasNoReadingRows() {
        XCTAssertEqual(built(turn([])).readingRows.count, 0)
    }

    // MARK: - Faithful to the Mac

    /// What the Mac's Focus puts at conversation level, as the ids the phone draws: the latest message,
    /// every boundary and every trailing one-call group, restricted to what is drawn.
    private func macTopLevel(_ b: HostedChatLayout.Turn) -> [String] {
        let blocks = b.turn.blocks
        let plan = FocusPlanner.plan(blocks: FoldBlock.blocks(from: blocks), outcome: FoldOutcome.of(b.turn),
                                     turnKey: b.turn.id)
        var agentIds = b.items.compactMap { item -> String? in
            if case .agent = item { return item.id } else { return nil }
        }[...]
        var idAt: [Int: String] = [:]
        for (i, block) in blocks.enumerated() {
            switch block {
            case .toolCall(let name, _, _, let meta):
                if ToolFoldPlanner.isAgent(name), meta.parentToolUseId == nil {
                    if let next = agentIds.popFirst() { idAt[i] = next }
                } else {
                    idAt[i] = "t" + (meta.toolUseId ?? "call-\(i)")
                }
            default:
                idAt[i] = "b\(i)"
            }
        }
        var indices: [Int] = []
        for item in plan {
            switch item {
            case .message(let m): indices += m.blockIndices
            case .boundary(let i): indices.append(i)
            case .group(let g): if g.callCount == 1 { indices += g.callIndices }
            case .activity: break
            }
        }
        let drawn = Set(b.items.map(\.id))
        return indices.compactMap { idAt[$0] }.filter { drawn.contains($0) }
    }

    func testTheItemsDrawnAtTopLevelAreExactlyWhatTheMacPutsAtConversationLevel() {
        for fixture in fixtures() {
            let b = built(fixture.turn)
            XCTAssertEqual(topLevel(b.readingRows), macTopLevel(b), fixture.name)
        }
    }

    // MARK: - Never lose an item

    func testEveryFixtureKeepsEveryItemOnceInOrder() {
        for fixture in fixtures() {
            let b = built(fixture.turn)
            XCTAssertEqual(flattened(b.readingRows), b.items.map(\.id), fixture.name)
        }
    }

    private enum Piece: CaseIterable { case text, whitespace, okCall, failedCall, ask, error, chip }

    private func blocks(for pieces: [Piece]) -> [DaemonTurnBlock] {
        var out: [DaemonTurnBlock] = []
        for (position, piece) in pieces.enumerated() {
            let id = "c\(position)"
            switch piece {
            case .text: out.append(text("words \(position)"))
            case .whitespace: out.append(.text("  \n"))
            case .okCall: out += [call(id), result(id)]
            case .failedCall: out += [call(id), result(id, error: true)]
            case .ask: out.append(ask())
            case .error: out.append(errorBlock())
            case .chip: out.append(chip())
            }
        }
        return out
    }

    /// Items whose block is whitespace-only text: drawn as nothing, left out of the reading.
    private func blankIds(_ b: HostedChatLayout.Turn) -> Set<String> {
        Set(b.items.compactMap { item -> String? in
            if case .block(_, .text(let s, _)) = item, !s.contains(where: { !$0.isWhitespace }) { return item.id }
            return nil
        })
    }

    func testNoSequenceOfBlocksEverLosesReordersOrDuplicatesAnItem() {
        let pieces = Piece.allCases
        var failures: [String] = []
        var fellBack: [String] = []
        var checked = 0
        for length in 0...5 {
            var total = 1
            for _ in 0..<length { total *= pieces.count }
            for n in 0..<total {
                var rest = n
                var sequence: [Piece] = []
                for _ in 0..<length { sequence.append(pieces[rest % pieces.count]); rest /= pieces.count }
                for complete in [true, false] {
                    let b = built(turn(blocks(for: sequence), complete: complete, id: "e"))
                    checked += 1
                    let blank = blankIds(b)
                    let all = b.items.map(\.id)
                    if ChatReading.isUnfolded(b.readingRows) {
                        if fellBack.count < 5 { fellBack.append("\(sequence) complete=\(complete)") }
                        if flattened(b.readingRows) != all, failures.count < 5 {
                            failures.append("fallback \(sequence) complete=\(complete)")
                        }
                    } else if flattened(b.readingRows).filter({ !blank.contains($0) }) != all.filter({ !blank.contains($0) }),
                              failures.count < 5 {
                        failures.append("\(sequence) complete=\(complete): \(flattened(b.readingRows)) vs \(all)")
                    }
                }
            }
        }
        XCTAssertGreaterThan(checked, 30_000)
        XCTAssertEqual(failures, [])
        // Every sequence now folds: a fallback here means a real mismatch, not a blank item.
        XCTAssertEqual(fellBack, [])
    }

    // MARK: - Realistic turns fold (they are not the fallback)

    private func rowsOf(_ blocks: [DaemonTurnBlock], complete: Bool = true) -> (HostedChatLayout.Turn, [ChatReading.Row]) {
        let b = built(turn(blocks, complete: complete))
        return (b, b.readingRows)
    }

    func testATurnWithBlankTextBetweenItsMessagesAndSeveralCallsFoldsIntoOneActivityRow() throws {
        let (b, rows) = rowsOf([
            text("on it"), .text("\n\n"), call("c1"), result("c1"), call("c2", "Read", "a"), result("c2"),
            call("c3"), result("c3"), text("done")])

        XCTAssertFalse(ChatReading.isUnfolded(rows))
        XCTAssertEqual(b.items.map(\.id), ["b0", "b1", "tc1", "tc2", "tc3", "b8"])
        XCTAssertEqual(rows.count, 2)
        let fold = try XCTUnwrap(folds(rows).first)
        XCTAssertEqual(fold.source, .activity)
        XCTAssertEqual(fold.memberIds, ["b0", "tc1", "tc2", "tc3"])
        XCTAssertEqual(rows[1].kind, .items(["b8"]))
    }

    func testABlankBlockBetweenTextAndAToolGroupStillFolds() throws {
        let (b, rows) = rowsOf([text("start"), .text("  \n"), call("c1"), result("c1"), call("c2"), result("c2")])

        XCTAssertFalse(ChatReading.isUnfolded(rows))
        XCTAssertEqual(b.items.map(\.id), ["b0", "b1", "tc1", "tc2"])
        XCTAssertEqual(topLevel(rows), ["b0"])
        XCTAssertEqual(folded(rows), ["tc1", "tc2"])
        XCTAssertEqual(try XCTUnwrap(folds(rows).first).source, .toolGroup)
    }

    func testABlockWithOneVisibleCharacterInThatPositionIsNeverDroppedAndIsShown() {
        let (b, rows) = rowsOf([text("start"), .text(" . "), call("c1"), result("c1"), call("c2"), result("c2")])

        XCTAssertFalse(ChatReading.isUnfolded(rows))
        XCTAssertEqual(b.items.map(\.id), ["b0", "b1", "tc1", "tc2"])
        XCTAssertEqual(flattened(rows), ["b0", "b1", "tc1", "tc2"])
        XCTAssertEqual(topLevel(rows), ["b0", "b1"])
    }

    func testATurnWithASubagentRowFoldsAndKeepsTheAgentRowOutOfTopLevel() {
        let (b, rows) = rowsOf([.text("\n")] + subagentBeforeReply())

        XCTAssertFalse(ChatReading.isUnfolded(rows))
        XCTAssertEqual(flattened(rows).count, b.items.count - 1)
        XCTAssertEqual(folded(rows).filter { $0.hasPrefix("a") }.count, 1)
        XCTAssertFalse(topLevel(rows).contains { $0.hasPrefix("a") })
    }

    func testATurnEndingInAnErrorFoldsAndKeepsTheErrorTopLevel() {
        let (b, rows) = rowsOf([text("go"), .text(" "), call("c1"), result("c1"), call("c2"), result("c2"), errorBlock()])

        XCTAssertFalse(ChatReading.isUnfolded(rows))
        XCTAssertEqual(topLevel(rows).last, b.items.last?.id)
        // No reply follows the tools, so the opening message is the latest message and stays top level.
        XCTAssertEqual(topLevel(rows), ["b0", "b6"])
        XCTAssertEqual(folded(rows), ["tc1", "tc2"])
    }

    func testATurnWithAnAskFoldsEachRunAndKeepsTheAskTopLevel() {
        let (b, rows) = rowsOf([
            text("a"), .text("\n"), call("c1"), result("c1"), call("c2"), result("c2"), ask(),
            call("c3"), result("c3"), call("c4"), result("c4"), text("end")])

        XCTAssertFalse(ChatReading.isUnfolded(rows))
        XCTAssertEqual(folds(rows).count, 2)
        XCTAssertTrue(topLevel(rows).contains("b6"))
        XCTAssertEqual(topLevel(rows).last, "b11")
        XCTAssertEqual(b.items.count, 8)
    }

    func testTheFallbackFlagIsTrueOnlyForTheUnfoldedRow() {
        XCTAssertTrue(ChatReading.isUnfolded(ChatReading.rows(itemIds: ["x", "y", "z"], positions: [0, 1, 2],
                                                              plan: simplePlan)))
        XCTAssertFalse(ChatReading.isUnfolded(ChatReading.rows(itemIds: ["x", "y"], positions: [0, 1], plan: simplePlan)))
    }

    func testANamedBlankItemMayBeAbsentButAnUnnamedMissingItemStillFallsBack() {
        let ids = ["x", "y", "z"]
        XCTAssertFalse(ChatReading.isUnfolded(ChatReading.rows(itemIds: ids, positions: [0, 1, 2], plan: simplePlan,
                                                               blankItemIds: ["z"])))
        XCTAssertTrue(ChatReading.isUnfolded(ChatReading.rows(itemIds: ids, positions: [0, 1, 2], plan: simplePlan,
                                                              blankItemIds: ["q"])))
    }

    // MARK: - A plan that does not line up draws the turn unfolded

    private let simplePlan = FocusPlanner.plan(
        blocks: [.prose(nonEmpty: true), .boundary(.note)], outcome: .completedOk, turnKey: "k")

    func testItemsThatMatchThePlanAreReadFromIt() {
        let rows = ChatReading.rows(itemIds: ["x", "y"], positions: [0, 1], plan: simplePlan)

        XCTAssertEqual(rows.count, 1)
        XCTAssertEqual(rows[0].id, "i:x")
        XCTAssertEqual(rows[0].kind, .items(["x", "y"]))
    }

    func testAPlanThatMissesADrawnItemDrawsEverythingUnfolded() {
        let ids = ["x", "y", "z"]
        let rows = ChatReading.rows(itemIds: ids, positions: [0, 1, 2], plan: simplePlan)

        XCTAssertEqual(rows.count, 1)
        XCTAssertEqual(rows[0].id, "i:all")
        XCTAssertEqual(rows[0].kind, .items(ids))
    }

    func testAPlanThatOrdersTwoItemsDifferentlyDrawsEverythingUnfolded() {
        let ids = ["x", "y"]
        let rows = ChatReading.rows(itemIds: ids, positions: [1, 0], plan: simplePlan)

        XCTAssertEqual(rows.count, 1)
        XCTAssertEqual(rows[0].id, "i:all")
        XCTAssertEqual(rows[0].kind, .items(ids))
    }

    func testPositionsThatDoNotMatchTheItemsDrawEverythingUnfolded() {
        let ids = ["x", "y"]
        let rows = ChatReading.rows(itemIds: ids, positions: [0], plan: simplePlan)

        XCTAssertEqual(rows.count, 1)
        XCTAssertEqual(rows[0].id, "i:all")
        XCTAssertEqual(rows[0].kind, .items(ids))
    }

    // MARK: - All activity is unchanged

    func testAllActivityDrawsTheSameItemsPlainItemsAndOwnBlockCountAsBefore() throws {
        let mixed = built(fixtures().first { $0.name == "mixed" }!.turn)
        XCTAssertEqual(mixed.items.map(\.id), ["b0", "tc1", "tc2", "b5", "b6"])
        XCTAssertEqual(mixed.plainItems.map(\.id), Array(repeating: "b", count: 7))
        XCTAssertEqual(mixed.ownBlockCount, 7)

        let ask = built(fixtures().first { $0.name == "ask between runs" }!.turn)
        XCTAssertEqual(ask.items.map(\.id), ["b0", "tc1", "tc2", "b5", "tc3", "tc4", "b10"])
        XCTAssertEqual(ask.plainItems.map(\.id), Array(repeating: "b", count: 11))
        XCTAssertEqual(ask.ownBlockCount, 11)

        let error = built(fixtures().first { $0.name == "error" }!.turn)
        XCTAssertEqual(error.items.map(\.id), ["b0", "tc1", "b3", "b4"])
        XCTAssertEqual(error.plainItems.map(\.id), Array(repeating: "b", count: 5))
        XCTAssertEqual(error.ownBlockCount, 5)

        let three = built(fixtures().first { $0.name == "three calls only" }!.turn)
        XCTAssertEqual(three.items.map(\.id), ["tc1", "tc2", "tc3"])
        XCTAssertEqual(three.plainItems.map(\.id), Array(repeating: "b", count: 6))
        XCTAssertEqual(three.ownBlockCount, 6)

        let one = built(fixtures().first { $0.name == "one call only" }!.turn)
        XCTAssertEqual(one.items.map(\.id), ["tc1"])
        XCTAssertEqual(one.plainItems.map(\.id), ["b", "b"])
        XCTAssertEqual(one.ownBlockCount, 2)

        let sub = built(turn(subagentBeforeReply()))
        let agent = try XCTUnwrap(agentId(sub))
        XCTAssertEqual(sub.items.map(\.id), ["b0", agent, "b6"])
        XCTAssertEqual(sub.plainItems.map(\.id), ["b", agent, "b"])
        XCTAssertEqual(sub.ownBlockCount, 3, "A subagent's blocks and the answer to its Agent call are not the main agent's")

        let empty = built(turn([]))
        XCTAssertEqual(empty.items.count, 0)
        XCTAssertEqual(empty.plainItems.count, 0)
        XCTAssertEqual(empty.ownBlockCount, 0)
    }

    // MARK: - Determinism

    func testTheSameTurnsGiveTheSameReadingTwice() {
        for fixture in fixtures() {
            XCTAssertEqual(built(fixture.turn).readingRows, built(fixture.turn).readingRows, fixture.name)
        }
    }

    // MARK: - The words of the control

    func testTheViewModeControlWords() {
        XCTAssertEqual(ChatReadingCopy.menuLabel, "Chat view")
        XCTAssertEqual(ChatReadingCopy.focus, "Focus")
        XCTAssertEqual(ChatReadingCopy.allActivity, "All activity")
        XCTAssertEqual(ChatReadingCopy.accessibilityValue(.focus), "Focus, activity folded")
        XCTAssertEqual(ChatReadingCopy.accessibilityValue(.allActivity), "All activity")
    }
}
