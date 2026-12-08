// NostromoKit — HostedChatLayout.swift
//
// How the phone's hosted chat draws its turns. The daemon appends every block to the turn that is
// current when the block ARRIVES, so a background subagent's late text, tool calls and results land
// in a later turn than the Agent call that started them (and after a later user message), tagged
// only with `parent_tool_use_id`. This file puts them back: a subagent's blocks are drawn under its
// Agent call, in the turn where that call is, as ONE row; nothing of a subagent is a top-level row
// or the main agent's reply.
//
// The grouping itself is Kit's `ToolFoldPlanner` (the Mac's fold): a turn's blocks are fed to it and
// it attaches the subagent's blocks to their Agent call. This file only (1) moves late blocks to the
// turn of their Agent call before feeding, (2) drops the blocks of a call outside the window, and
// (3) turns the planner's groups into rows. Pure: no store, no view.
//
// The rules:
//  * a block with a `parent_tool_use_id` goes to the turn of the Agent/Task call with that id; when
//    that call is not in the held turns (older than the window), the block is not drawn at all (the
//    host still has it);
//  * a result that answers an Agent call from a later turn (the background agent's final result)
//    goes to the call's turn too;
//  * a subagent block the fold cannot attach (parent `"?"` with no unfinished Agent) is not drawn;
//  * `ownBlockCount` counts only the blocks that are the main agent's, so a background agent's
//    progress is never "new content" for the Latest button, the tab dot or haptics.

import Foundation

public struct HostedChatLayout {

    /// One thing a turn draws, in order.
    public enum Item {
        /// A block drawn as itself; `index` is its place in the daemon turn's `blocks` (the key of a
        /// question card).
        case block(index: Int, DaemonTurnBlock)
        /// One tool call of the main agent.
        case tool(key: String, HostedChatToolRow)
        /// A subagent: one collapsed row.
        case agent(HostedSubagentRow)

        /// A stable identity for a list.
        public var id: String {
            switch self {
            case .block(let index, _): return "b\(index)"
            case .tool(let key, _): return "t\(key)"
            case .agent(let agent): return "a\(agent.key)"
            }
        }
    }

    public struct Turn {
        public let turn: DaemonTurn
        public let items: [Item]
        /// The blocks that are the main agent's (not a subagent's), for the Latest button.
        public let ownBlockCount: Int
    }

    public let turns: [Turn]

    public init(turns held: [DaemonTurn], host: String) {
        // Where each Agent/Task call lives.
        var agentTurn: [String: Int] = [:]
        for (t, turn) in held.enumerated() {
            for block in turn.blocks {
                if case .toolCall(let name, _, _, let meta) = block, ToolFoldPlanner.isAgent(name),
                   meta.parentToolUseId == nil, let id = meta.toolUseId {
                    agentTurn[id] = t
                }
            }
        }

        // Split each turn's blocks into those it keeps and those that belong to another turn's agent.
        var kept: [[(index: Int?, block: DaemonTurnBlock)]] = Array(repeating: [], count: held.count)
        var moved: [[DaemonTurnBlock]] = Array(repeating: [], count: held.count)
        for (t, turn) in held.enumerated() {
            for (i, block) in turn.blocks.enumerated() {
                switch Self.home(of: block, in: t, agentTurn: agentTurn) {
                case .stay:        kept[t].append((i, block))
                case .move(let to): moved[to].append(block)
                case .drop:        break
                }
            }
        }

        var built: [Turn] = []
        for (t, turn) in held.enumerated() {
            let fed = kept[t] + moved[t].map { (index: nil, block: $0) }
            built.append(Self.build(turn, fed: fed, host: host))
        }
        turns = built
    }

    /// The agent that most plausibly asked for a waiting tool prompt: the one running subagent call
    /// that matches the prompt's tool and target, when no call of the main agent matches as well.
    /// Nil when it cannot be told (the prompt is then drawn without the line, still top-level).
    public func agentAsking(tool: String, target: String) -> String? {
        func matches(_ row: HostedChatToolRow) -> Bool {
            guard row.isRunning, row.toolName == tool else { return false }
            return target.isEmpty || row.target == target || row.inputText.contains(target)
        }
        var found: [String] = []
        for turn in turns {
            for item in turn.items {
                switch item {
                case .tool(_, let row) where matches(row): return nil
                case .agent(let agent):
                    if agent.entries.contains(where: { if case .tool(let r) = $0 { return matches(r) } else { return false } }) {
                        found.append(agent.title)
                    }
                default: break
                }
            }
        }
        return found.count == 1 ? found[0] : nil
    }

    // MARK: - Routing

    private enum Home { case stay, move(to: Int), drop }

    private static func home(of block: DaemonTurnBlock, in t: Int, agentTurn: [String: Int]) -> Home {
        switch block {
        case .text(_, let parent):
            return route(parent: parent, in: t, agentTurn: agentTurn)
        case .toolCall(_, _, _, let meta):
            return route(parent: meta.parentToolUseId, in: t, agentTurn: agentTurn)
        case .toolResult(_, _, let meta):
            if meta.parentToolUseId == nil, let id = meta.toolUseId, let at = agentTurn[id] {
                return at == t ? .stay : .move(to: at)
            }
            return route(parent: meta.parentToolUseId, in: t, agentTurn: agentTurn)
        default:
            return .stay
        }
    }

    private static func route(parent: String?, in t: Int, agentTurn: [String: Int]) -> Home {
        guard let parent else { return .stay }
        if parent == "?" { return .stay }   // the fold attaches it, or it is dropped below
        guard let at = agentTurn[parent] else { return .drop }
        return at == t ? .stay : .move(to: at)
    }

    // MARK: - Building a turn

    private static func build(_ turn: DaemonTurn, fed: [(index: Int?, block: DaemonTurnBlock)], host: String) -> Turn {
        let blocks = fed.map(\.block)
        let fold = FoldBlock.blocks(from: blocks)
        let planned = ToolFoldPlanner.plan(blocks: fold, outcome: FoldOutcome.of(turn.withBlocks(blocks)),
                                           turnKey: turn.id)
        let rowTurn = turn.withBlocks(blocks)
        let rows = HostedChatToolRow.rows(in: rowTurn, host: host)
        // Call rows by the position of their call among the fed blocks.
        var rowAt: [Int: HostedChatToolRow] = [:]
        var calls = 0
        for (i, block) in blocks.enumerated() {
            if case .toolCall = block { rowAt[i] = rows[calls]; calls += 1 }
        }

        let results = agentResultCounts(blocks)

        var items: [Item] = []
        for item in planned {
            switch item {
            case .block(let i):
                if fold[i].parentId != nil { continue }   // a subagent block with nowhere to go
                if let origin = fed[i].index { items.append(.block(index: origin, blocks[i])) }
            case .group(let group):
                for (slot, callIndex) in group.callIndices.enumerated() {
                    let call = group.calls[slot]
                    guard call.parentId == nil, let row = rowAt[callIndex] else { continue }
                    if ToolFoldPlanner.isAgent(call.name) {
                        let inner = (group.subagentBlocks[callIndex] ?? []).compactMap { sub -> HostedSubagentRow.Entry? in
                            switch blocks[sub] {
                            case .text(let text, _): return text.contains { !$0.isWhitespace } ? .text(text) : nil
                            case .toolCall:
                                return rowAt[sub].map { .tool($0) }
                            default: return nil
                            }
                        }
                        items.append(.agent(HostedSubagentRow(call: call, row: row, entries: inner,
                                                              resultCount: call.toolUseId.flatMap { results[$0] } ?? 0,
                                                              turnIsRunning: !turn.isComplete)))
                    } else {
                        items.append(.tool(key: call.toolUseId ?? "call-\(callIndex)", row))
                    }
                }
            }
        }
        let own = turn.blocks.filter { $0.subagentParent == nil }.count
        return Turn(turn: turn, items: items, ownBlockCount: own)
    }

    /// How many results (acknowledgement and final) each tool call id got.
    private static func agentResultCounts(_ blocks: [DaemonTurnBlock]) -> [String: Int] {
        var counts: [String: Int] = [:]
        for case .toolResult(_, _, let meta) in blocks where meta.parentToolUseId == nil {
            if let id = meta.toolUseId { counts[id, default: 0] += 1 }
        }
        return counts
    }
}

// MARK: - The subagent row

/// One subagent as one collapsed row: its name from the Agent call, a live state line, and what it
/// did (its tool rows and text) behind the expand.
public struct HostedSubagentRow {

    public enum Entry {
        case text(String)
        case tool(HostedChatToolRow)
    }

    public enum State: Equatable {
        case running
        case runningInBackground
        case finished
        case failed
        /// The turn ended (Stop) before the agent reported.
        case stopped
    }

    public let key: String
    /// `general-purpose · Review the plan`, from the Agent call's own input.
    public let title: String
    public let state: State
    /// The subagent's tool calls so far.
    public let stepCount: Int
    public let entries: [Entry]
    public let isError: Bool

    /// `running in the background · 12 steps`, then `finished · 12 steps` / `failed · 12 steps`.
    public var stateLine: String {
        let word: String
        switch state {
        case .running:             word = "running"
        case .runningInBackground: word = "running in the background"
        case .finished:            word = "finished"
        case .failed:              word = "failed"
        case .stopped:             word = "stopped"
        }
        return stepCount == 0 ? word : "\(word) · \(stepCount) \(stepCount == 1 ? "step" : "steps")"
    }

    init(call: FoldCall, row: HostedChatToolRow, entries: [Entry], resultCount: Int, turnIsRunning: Bool) {
        key = call.toolUseId ?? "agent-\(call.inputSummary)"
        title = Self.title(for: call, fallback: row.collapsedLine)
        self.entries = entries
        stepCount = entries.reduce(0) { if case .tool = $1 { return $0 + 1 } else { return $0 } }
        isError = row.isError
        let background = Self.runsInBackground(call.inputFull)
        // A background agent answers twice: once to say it started, once with its report.
        let reported = background ? resultCount >= 2 : resultCount >= 1
        if row.isError { state = .failed }
        else if reported { state = .finished }
        else if background { state = .runningInBackground }
        else { state = turnIsRunning ? .running : .stopped }
    }

    private static func runsInBackground(_ input: String) -> Bool {
        let squeezed = input.filter { !$0.isWhitespace }
        return squeezed.contains("\"run_in_background\":true")
    }

    private static func title(for call: FoldCall, fallback: String) -> String {
        guard let data = call.inputFull.data(using: .utf8),
              let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return fallback }
        let kind = (object["subagent_type"] as? String) ?? call.name
        guard let description = object["description"] as? String, !description.isEmpty else { return fallback }
        return FoldTextSanitizer.sanitize("\(kind)\(ToolGroupSummary.separator)\(description)")
    }
}

// MARK: - Helpers

extension DaemonTurn {
    /// The same turn with other blocks.
    func withBlocks(_ blocks: [DaemonTurnBlock]) -> DaemonTurn {
        DaemonTurn(id: id, userInput: userInput, timestamp: timestamp, blocks: blocks, isComplete: isComplete,
                   origin: origin, userParts: userParts, sentFrom: sentFrom)
    }
}

extension DaemonTurnBlock {
    /// The Agent/Task call a subagent said or did this under, nil for the main agent's own block.
    var subagentParent: String? {
        switch self {
        case .text(_, let parent): return parent
        case .toolCall(_, _, _, let meta), .toolResult(_, _, let meta): return meta.parentToolUseId
        default: return nil
        }
    }
}

private extension FoldBlock {
    var parentId: String? {
        switch self {
        case .prose(_, let parent): return parent
        case .toolCall(let call): return call.parentId
        case .toolResult(let result): return result.parentId
        case .boundary, .hidden: return nil
        }
    }
}
