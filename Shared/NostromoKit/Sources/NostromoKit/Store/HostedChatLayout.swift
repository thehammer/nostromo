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
//  * a subagent block whose parent is unknown (`"?"`) is not drawn, whatever agent is open: it never
//    joins another agent's row and is never top-level;
//  * a BACKGROUND agent's row finishes from the later turn whose origin is a task wake
//    (`{"type":"task_wake","items":[{"tool_use_id":…,"kind":"agent","outcome":"completed"|"failed"|
//    "stopped"}]}`): the CLI sends no second `tool_result` for the call. A foreground agent finishes at
//    its single result. A background agent is read from the Agent call's input (parsed as JSON, never a
//    substring) OR a wake that names it OR a launch-ack first result, so a folded input is not read as
//    foreground. A background row older than the last compaction the phone can see says "state
//    unknown"; a restart leaves no mark the phone can see, so none is judged;
//  * `ownBlockCount` counts only the blocks that are the main agent's, so a background agent's
//    progress is never "new content" for the Latest button, the tab dot or haptics. An Agent call's
//    results (the launch ack, a foreground answer) do not count either; the completion is news once,
//    as the wake turn the main agent then answers.
//
// `Turn.items` is the hosted chat's drawing (expandable rows). `Turn.plainItems` is the primary's
// transcript: the main agent's blocks exactly as the transcript has always drawn them, with each
// subagent a non-expanding row (title and state); it carries no tool input or output.
//
// Building is per turn and pure, so a new layout may reuse a turn of the previous one (`reusing:`)
// when everything that turn is built from is equal: its own daemon turn, the blocks routed to it,
// the host, the task-wake outcomes of its own Agent calls, which of the Agent ids its results name
// are Agent calls in the window, and whether it is older than the last compaction. A reused turn is
// the very value a fresh build would give. So a call or a wake in one turn rebuilds only the turns
// it changes, not the whole window.

import Foundation

/// `@unchecked Sendable`: built off the main actor and handed to it (`HostedChatStore`). Every stored
/// property is an immutable value (the daemon's turns and what was drawn from them); nothing refers to
/// shared state, but the wire types it holds are not declared `Sendable`.
public struct HostedChatLayout: @unchecked Sendable {

    /// One thing a turn draws, in order.
    public enum Item: Equatable {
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

    /// What the primary's transcript draws: blocks as themselves, a subagent as a plain row.
    public enum PlainItem: Equatable {
        case block(DaemonTurnBlock)
        case agent(HostedSubagentRow)

        public var id: String {
            switch self {
            case .block: return "b"
            case .agent(let agent): return "a\(agent.key)"
            }
        }
    }

    public struct Turn: Equatable {
        public let turn: DaemonTurn
        public let items: [Item]
        public let plainItems: [PlainItem]
        /// The blocks that are the main agent's (not a subagent's), for the Latest button.
        public let ownBlockCount: Int
        /// The Focus reading of `items` (the Mac's Focus rule): which items are drawn as themselves and
        /// which sit behind a fold. `[]` when the turn draws no item.
        public let readingRows: [ChatReading.Row]
    }

    public let turns: [Turn]
    /// How many of `turns` this layout built rather than took from `reusing` (all of them without it).
    public let builtTurnCount: Int
    /// What each of `turns` was built from, in the same order: the key for reusing it next time.
    private let inputs: [TurnInputs]

    /// `host` words the hosted chat's expanded tool output; the primary's transcript draws no such
    /// output (`plainItems`) and passes none. `previous`: the layout this one replaces; a turn whose
    /// inputs are unchanged is taken from it instead of being built again.
    public init(turns held: [DaemonTurn], host: String = "", reusing previous: HostedChatLayout? = nil) {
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

        // What the later task-wake turns say about each Agent call, and where the last compaction is.
        var wake: [String: String] = [:]
        var lastCompaction = -1
        for (t, turn) in held.enumerated() {
            if case .localCommand(_, _, _, _, _, let compact)? = turn.origin, let compact, !compact.failed {
                lastCompaction = t
            }
            for item in turn.origin?.taskWakeItems ?? [] {
                guard let id = item.toolUseId, agentTurn[id] != nil else { continue }
                if Self.isTerminal(wake[id]) && !Self.isTerminal(item.outcome) { continue }
                wake[id] = item.outcome
            }
        }
        let context = Context(wake: wake, agentIds: Set(agentTurn.keys), lastCompaction: lastCompaction)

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

        // The previous layout's turns by id; a match is reused only when its inputs are equal.
        var previousAt: [String: Int] = [:]
        for (j, laidOut) in (previous?.turns ?? []).enumerated() { previousAt[laidOut.turn.id] = j }

        var built: [Turn] = []
        var keys: [TurnInputs] = []
        var buildCount = 0
        for (t, turn) in held.enumerated() {
            let fed = kept[t] + moved[t].map { (index: nil, block: $0) }
            let fedBlocks = fed.map(\.block)
            let key = TurnInputs(turn: turn, fedIndices: fed.map(\.index), fedBlocks: fedBlocks, host: host,
                                 wake: Self.wake(of: fedBlocks, in: context),
                                 answeredAgents: Self.answeredAgents(by: turn.blocks + fedBlocks, in: context),
                                 beforeCompaction: t < context.lastCompaction)
            if let previous, let j = previousAt[turn.id], previous.inputs[j] == key {
                built.append(previous.turns[j])
            } else {
                built.append(Self.build(turn, at: t, fed: fed, host: host, context: context))
                buildCount += 1
            }
            keys.append(key)
        }
        turns = built
        inputs = keys
        builtTurnCount = buildCount
    }

    /// Everything `build` reads for one turn. `build` is pure, so equal inputs give an equal turn. Of
    /// the window-wide context it holds only what `build` reads for this turn: the wake outcomes of the
    /// Agent calls it is fed (`HostedSubagentRow`'s `wake`), and which of the ids its own and fed results
    /// answer are Agent calls (`answers(agents:)`, for `plainItems` and `ownBlockCount`).
    private struct TurnInputs: Equatable {
        let turn: DaemonTurn
        let fedIndices: [Int?]
        let fedBlocks: [DaemonTurnBlock]
        let host: String
        let wake: [String: String]
        let answeredAgents: Set<String>
        let beforeCompaction: Bool
    }

    /// The wake outcome of each call among `blocks` that has one (only Agent calls do).
    private static func wake(of blocks: [DaemonTurnBlock], in context: Context) -> [String: String] {
        var found: [String: String] = [:]
        for case .toolCall(_, _, _, let meta) in blocks {
            if let id = meta.toolUseId, let outcome = context.wake[id] { found[id] = outcome }
        }
        return found
    }

    /// The ids of main-agent results among `blocks` that answer an Agent call of the window.
    private static func answeredAgents(by blocks: [DaemonTurnBlock], in context: Context) -> Set<String> {
        var found: Set<String> = []
        for case .toolResult(_, _, let meta) in blocks where meta.parentToolUseId == nil {
            if let id = meta.toolUseId, context.agentIds.contains(id) { found.insert(id) }
        }
        return found
    }

    private static func isTerminal(_ outcome: String?) -> Bool {
        outcome == "completed" || outcome == "failed" || outcome == "stopped"
    }

    private struct Context {
        let wake: [String: String]
        let agentIds: Set<String>
        let lastCompaction: Int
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
        if parent == "?" { return .drop }   // unknown parent: never another agent's, never top-level
        guard let at = agentTurn[parent] else { return .drop }
        return at == t ? .stay : .move(to: at)
    }

    // MARK: - Building a turn

    private static func build(_ turn: DaemonTurn, at t: Int, fed: [(index: Int?, block: DaemonTurnBlock)], host: String,
                              context: Context) -> Turn {
        let blocks = fed.map(\.block)
        let fold = FoldBlock.blocks(from: blocks)
        let rowTurn = turn.withBlocks(blocks)
        let outcome = FoldOutcome.of(rowTurn)
        let planned = ToolFoldPlanner.plan(blocks: fold, outcome: outcome, turnKey: turn.id)
        let rows = HostedChatToolRow.rows(in: rowTurn, host: host)
        // Call rows by the position of their call among the fed blocks.
        var rowAt: [Int: HostedChatToolRow] = [:]
        var calls = 0
        for (i, block) in blocks.enumerated() {
            if case .toolCall = block { rowAt[i] = rows[calls]; calls += 1 }
        }

        let results = agentResults(blocks)

        var items: [Item] = []
        var positions: [Int] = []
        var agentRows: [Int: HostedSubagentRow] = [:]
        for item in planned {
            switch item {
            case .block(let i):
                if fold[i].parentId != nil { continue }   // a subagent block with nowhere to go
                if let origin = fed[i].index {
                    items.append(.block(index: origin, blocks[i]))
                    positions.append(i)
                }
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
                        let id = call.toolUseId
                        let agent = HostedSubagentRow(call: call, row: row, entries: inner,
                                                      results: id.flatMap { results[$0] } ?? [],
                                                      wake: id.flatMap { context.wake[$0] },
                                                      beforeCompaction: t < context.lastCompaction,
                                                      turnIsRunning: !turn.isComplete)
                        agentRows[callIndex] = agent
                        items.append(.agent(agent))
                        positions.append(callIndex)
                    } else {
                        items.append(.tool(key: call.toolUseId ?? "call-\(callIndex)", row))
                        positions.append(callIndex)
                    }
                }
            }
        }

        // The primary's drawing: the main agent's blocks in arrival order, as the transcript always
        // drew them; an Agent call is its row, and its results (state lives in the row) are not drawn.
        var plain: [PlainItem] = []
        for (i, block) in blocks.enumerated() {
            if block.subagentParent != nil { continue }
            if case .toolCall(let name, _, _, _) = block, ToolFoldPlanner.isAgent(name) {
                if let agent = agentRows[i] { plain.append(.agent(agent)) }
            } else if block.answers(agents: context.agentIds) {
                continue
            } else {
                plain.append(.block(block))
            }
        }

        let own = turn.blocks.filter { $0.subagentParent == nil && !$0.answers(agents: context.agentIds) }.count
        var blank: Set<String> = []
        for (item, position) in zip(items, positions) {
            if case .block(_, .text(let text, _)) = item, !text.contains(where: { !$0.isWhitespace }) {
                blank.insert(item.id)
            }
        }
        let reading = ChatReading.rows(itemIds: items.map(\.id), positions: positions,
                                       plan: FocusPlanner.plan(blocks: fold, outcome: outcome, turnKey: turn.id),
                                       blankItemIds: blank)
        return Turn(turn: turn, items: items, plainItems: plain, ownBlockCount: own, readingRows: reading)
    }

    /// The contents of the results (acknowledgement, answer) each tool call id got, in order.
    private static func agentResults(_ blocks: [DaemonTurnBlock]) -> [String: [String]] {
        var found: [String: [String]] = [:]
        for case .toolResult(let content, _, let meta) in blocks where meta.parentToolUseId == nil {
            if let id = meta.toolUseId { found[id, default: []].append(content) }
        }
        return found
    }
}

// MARK: - The subagent row

/// One subagent as one collapsed row: its name from the Agent call, a live state line, and what it
/// did (its tool rows and text) behind the expand.
public struct HostedSubagentRow: Equatable {

    public enum Entry: Equatable {
        case text(String)
        case tool(HostedChatToolRow)
    }

    public enum State: Equatable {
        case running
        case runningInBackground
        case finished
        case failed
        /// The turn ended (Stop) before the agent reported, or the host said it was stopped.
        case stopped
        /// A background agent the phone can no longer follow (a compaction came after it started), or
        /// whose Agent call was folded so far that the phone cannot tell how it runs.
        case unknown
    }

    public let key: String
    /// `general-purpose · Review the plan`, from the Agent call's own input; `Agent` when the input is
    /// folded.
    public let title: String
    /// What the transcript has always drawn for the call (`Agent — summary`): the primary's row title.
    public let plainTitle: String
    public let state: State
    /// The subagent's tool calls so far.
    public let stepCount: Int
    public let entries: [Entry]
    public let isError: Bool

    /// `running in the background · 12 steps`, then `finished · 12 steps` / `failed · 12 steps`.
    public var stateLine: String {
        stepCount == 0 ? stateWord : "\(stateWord) · \(stepCount) \(stepCount == 1 ? "step" : "steps")"
    }

    /// The state alone, for the row that shows nothing of what the agent did.
    public var stateWord: String {
        switch state {
        case .running:             return "running"
        case .runningInBackground: return "running in the background"
        case .finished:            return "finished"
        case .failed:              return "failed"
        case .stopped:             return "stopped"
        case .unknown:             return "state unknown"
        }
    }

    /// `results`: what the call's own results said, in order. `wake`: the outcome a later task-wake
    /// turn gave this call, if one did.
    init(call: FoldCall, row: HostedChatToolRow, entries: [Entry], results: [String], wake: String?,
         beforeCompaction: Bool, turnIsRunning: Bool) {
        key = call.toolUseId ?? "agent-\(call.inputSummary)"
        let parsed = Self.parse(call.inputFull)
        title = Self.title(for: call, parsed: parsed)
        plainTitle = "\(call.name) — \(call.inputSummary)"
        self.entries = entries
        stepCount = entries.reduce(0) { if case .tool = $1 { return $0 + 1 } else { return $0 } }
        isError = row.isError
        let launchedAck = results.first.map(Self.isLaunchAck) ?? false
        let background = wake != nil || launchedAck || (parsed?["run_in_background"] as? Bool) == true
        if background {
            switch wake {
            case "completed"?: state = .finished
            case "failed"?:    state = .failed
            case "stopped"?:   state = .stopped
            default:
                if row.isError && !results.isEmpty && !launchedAck { state = .failed }
                else { state = beforeCompaction ? .unknown : .runningInBackground }
            }
        } else if row.isError { state = .failed }
        else if parsed == nil {
            // The input is folded: the phone cannot tell whether this runs in the background, so a
            // result is not taken for the answer.
            state = turnIsRunning ? .running : .unknown
        }
        else if !results.isEmpty { state = .finished }
        else { state = turnIsRunning ? .running : .stopped }
    }

    private static func isLaunchAck(_ content: String) -> Bool {
        content.hasPrefix("Async agent launched")
    }

    private static func parse(_ input: String) -> [String: Any]? {
        guard let data = input.data(using: .utf8) else { return nil }
        return (try? JSONSerialization.jsonObject(with: data)) as? [String: Any]
    }

    private static func title(for call: FoldCall, parsed object: [String: Any]?) -> String {
        guard let object else { return call.name }
        let kind = (object["subagent_type"] as? String) ?? call.name
        guard let description = object["description"] as? String, !description.isEmpty else { return call.name }
        return FoldTextSanitizer.sanitize("\(kind)\(ToolGroupSummary.separator)\(description)")
    }
}

// MARK: - Helpers

extension DaemonTurn {
    /// The same turn with other blocks.
    func withBlocks(_ blocks: [DaemonTurnBlock]) -> DaemonTurn {
        DaemonTurn(id: id, userInput: userInput, timestamp: timestamp, blocks: blocks, isComplete: isComplete,
                   origin: origin, userParts: userParts, sentFrom: sentFrom,
                   imageCount: imageCount)
    }
}

extension DaemonTurnBlock {
    /// A result that answers one of these Agent calls (the row says what it came to).
    func answers(agents: Set<String>) -> Bool {
        if case .toolResult(_, _, let meta) = self, meta.parentToolUseId == nil, let id = meta.toolUseId {
            return agents.contains(id)
        }
        return false
    }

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
