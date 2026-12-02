import Foundation
import NostromoKit

// MARK: - Turn (one user→assistant exchange)

/// One complete user→assistant exchange. Blocks accumulate live as Claude streams.
///
/// Two distinct notions of identity live on this type, and conflating them is
/// what produced the reconnect duplication bug (see `TurnReconciler`):
///
///   - `id` is **view identity**. Assigned once, when the client first sees a
///     turn, and carried forward across every reattach. `ReplView` keys its
///     materialized views by it.
///   - `(epoch, daemonId)` is the turn's **current wire address**, rewritten on
///     every reattach. The daemon re-numbers turns from `t0` each time its
///     `SessionTranscript` is rebuilt, so a bare `daemonId` is ambiguous across
///     daemon restarts.
struct ChatTurn: Identifiable {
    /// Reassigned only by `carryingIdentity(of:)`, on the reconcile path.
    private(set) var id: UUID
    /// The user's message. Mutable because `TurnPayloadStore` swaps the full
    /// text for a bounded prefix when the turn goes cold.
    var userInput:   String
    /// The messages of a merged turn, as typed, in order (two or more); empty for a normal turn.
    /// `userInput` is them joined by a blank line, which is what identity uses.
    var userParts:   [String]    = []
    /// The device this message was sent from (Act tier). Set only by the daemon's turn; a turn the
    /// operator typed never has one, whatever its text says.
    var sentFrom:    DeviceSentFrom? = nil
    /// Image files the user attached to this message. Only the optimistic local
    /// echo carries them (the daemon's replayed record holds no paths), so they
    /// show for as long as this pane has been open.
    var imageURLs:   [URL]       = []
    var timestamp:   Date
    /// The daemon's raw ISO-8601 timestamp string, exactly as it appeared in the
    /// record. `timestamp` is lossy for identity purposes — a turn with no
    /// timestamp in the stream decodes to `Date()`, which differs on every
    /// reattach — so cross-epoch matching uses this instead.
    var timestampRaw: String?  = nil
    var blocks:      [TurnBlock] = []
    var isComplete:  Bool        = false
    /// The daemon's turn id **within the current epoch**, used to apply
    /// incremental `TurnDelta`s to the right turn. Nil for locally-built turns
    /// (optimistic echoes) until the matching `turnStarted` delta adopts them.
    var daemonId:    String?     = nil
    /// Which daemon-side transcript lifetime `daemonId` belongs to. Incremented
    /// by `ChatSession` on every attach snapshot. Delta lookups filter on the
    /// current epoch so a re-issued `t30` can never land on an ancient turn.
    var epoch:       Int         = 0
    /// Non-nil for the synthetic turns that keep the transcript honest about
    /// history it cannot show. These carry no daemon address and never match
    /// during reconciliation.
    var marker:      Marker?     = nil
    /// Original content lengths, retained when `TurnPayloadStore` truncated this
    /// turn's text into a skeleton. Nil while the turn holds its full payload.
    ///
    /// Without this a cold turn would estimate its height from the 512-character
    /// prefix that survived truncation, and a 40 KB turn would claim to be three
    /// lines tall — collapsing the document and destroying the scroll position.
    var truncatedLengths: TruncatedLengths? = nil
    /// Block index → the Agent/Task call whose subagent said that `.text` block (`"?"` when
    /// unknown). Absent for the main agent's own prose, so a turn without subagents has an
    /// empty map. It rides beside `blocks` rather than inside `.text` so the ~40 sites that
    /// match `.text(let s)` stay as they are; use `removeLeadingBlocks` to drop blocks from
    /// the front, which keeps the indices honest.
    var subagentTextParents: [Int: String] = [:]
    /// Memo for `terminalOriginExtraText` (see `TurnOrigin.swift`).
    let originExtraCache = TerminalOriginExtraCache()
    /// What opened this turn when the user did not type it: output from a terminal the agent
    /// follows, or a follow notice (`TurnOrigin.swift`). Such a turn shows blocks, not a bubble.
    var origin: TurnOriginWire? = nil
    /// The optimistic echo of a typed slash command (`/context`), before the daemon says what it was.
    /// Drawn as one muted line, never a bubble: a local command is not a message from the user. The
    /// daemon's turn then adopts it as a record (`.localCommand` origin) or, for a prompt-type command,
    /// as the ordinary bubble (`ChatSession.apply`). Only set when the daemon speaks `slash_commands_v1`.
    var pendingCommand = false
    /// How a pending command echo ended without an answer: the send did not leave the process, or the
    /// session ended with the command unanswered. Nil while it is still waiting (`/x · sent`).
    var pendingCommandEnd: PendingCommandEnd? = nil

    /// The end state of a typed slash command that never got an answer.
    enum PendingCommandEnd: Equatable {
        case notSent
        case noAnswer

        var words: String {
            switch self {
            case .notSent: return "not sent"
            case .noAnswer: return "no answer"
            }
        }
    }

    /// Character counts for a turn whose text has been compressed away.
    struct TruncatedLengths {
        let userInput: Int
        /// Parallel to `ChatTurn.blocks`.
        let blocks: [Int]
        /// Parallel to `ChatTurn.userParts` (empty for a normal turn).
        var userParts: [Int] = []
    }

    /// A synthetic, operator-visible statement about missing history.
    enum Marker: Equatable {
        /// The client was away for longer than the daemon's attach window, so
        /// turns between the retained history and the snapshot are missing.
        case gap
        /// Retention hit `TurnPayloadStore.maxRetainedTurns` and the oldest
        /// turns were dropped. Pinned at the top of the transcript.
        case historyUnavailable
        /// A model-switching note for a session that has no turn yet, so there is
        /// no turn to hang it on. `ChatSession` drops it when the first turn
        /// arrives carrying the same note as a leading block.
        case note(String)
        /// Queued typed messages were lost with the session or the daemon (message queue S2). Local only:
        /// the reconciler sets it aside and puts it back, so it is never matched or duplicated.
        case queuedNotSent(count: Int)
    }

    var isGapMarker: Bool { marker == .gap }

    init(id: UUID = UUID(),
         userInput: String,
         timestamp: Date,
         timestampRaw: String? = nil,
         blocks: [TurnBlock] = [],
         isComplete: Bool = false,
         daemonId: String? = nil,
         epoch: Int = 0,
         marker: Marker? = nil,
         subagentTextParents: [Int: String] = [:],
         origin: TurnOriginWire? = nil,
         userParts: [String] = [],
         sentFrom: DeviceSentFrom? = nil) {
        self.userParts    = userParts
        self.sentFrom     = sentFrom
        self.subagentTextParents = subagentTextParents
        self.origin       = origin
        self.id           = id
        self.userInput    = userInput
        self.timestamp    = timestamp
        self.timestampRaw = timestampRaw
        self.blocks       = blocks
        self.isComplete   = isComplete
        self.daemonId     = daemonId
        self.epoch        = epoch
        self.marker       = marker
    }

    /// A marker turn, rendered as a plain statement rather than a chat exchange.
    static func marker(_ kind: Marker, timestamp: Date = Date()) -> ChatTurn {
        // The synthetic timestamp is what keeps two markers apart. Sharing one
        // `contentKey` would collide them in the virtualizer's height cache and
        // in its index-by-key lookup, so a scroll anchor resting on a gap marker
        // could resolve to the unavailable-history marker after a splice and
        // jump the operator's position to the top of the transcript.
        ChatTurn(userInput: "", timestamp: timestamp,
                 timestampRaw: "marker-\(kind)-\(timestamp.timeIntervalSince1970)",
                 isComplete: true, marker: kind)
    }

    /// Drop the first `count` blocks, moving `subagentTextParents` with the blocks that stay.
    mutating func removeLeadingBlocks(_ count: Int) {
        guard count > 0 else { return }
        blocks.removeFirst(count)
        subagentTextParents = Dictionary(uniqueKeysWithValues: subagentTextParents.compactMap { index, parent in
            index >= count ? (index - count, parent) : nil
        })
    }

    /// This turn, wearing `other`'s view identity.
    ///
    /// The reconciler's whole job in one method: an attach snapshot carries the
    /// current wire address for a turn we already have, and the turn's *view*
    /// identity must survive that. `id` is otherwise immutable — reassigning it
    /// anywhere else would orphan a materialized view.
    func carryingIdentity(of other: ChatTurn) -> ChatTurn {
        var out = self
        out.id = other.id
        return out
    }
}

// MARK: - Cross-epoch identity

extension ChatTurn {

    /// Identity of the underlying record entry, independent of which daemon
    /// epoch delivered it.
    ///
    /// The daemon's own turn ids restart at `t0` on every restart
    /// (`stream_json.rs` `alloc_id`), so they cannot anchor identity. What *is*
    /// stable is the pair (record timestamp, user text): both come from the same
    /// JSONL line whether the daemon parsed it live or re-read it from disk.
    var identityKey: String {
        "\(timestampRaw ?? "-")|\(userInput.prefix(Self.identityPrefix))"
    }

    /// How much of `userInput` participates in identity.
    ///
    /// Must be **≤ `TurnPayloadStore.prefixLength`**, or a turn that has been
    /// compacted would compute a different `identityKey` than its uncompacted
    /// self: the reconciler would then fail to match it against the snapshot and
    /// insert a gap marker claiming history is missing when it is right there.
    static let identityPrefix = 240

    /// `identityKey` plus the turn's durable block shape.
    ///
    /// Used as the height-cache key in `TurnListVirtualizer` (rendered height is
    /// a function of block shape) — **not** as the reconciliation match key. See
    /// `TurnReconciler.matches` for why block shape can legitimately differ
    /// between two views of the same turn.
    var contentKey: String {
        let durable = blocks.filter { $0.isDurable }
        return "\(identityKey)|\(durable.count)|\(durable.map { $0.kindCode }.joined())"
    }

    /// Character count of the user's message before any truncation.
    var userInputLength: Int {
        truncatedLengths?.userInput ?? userInput.count
    }

    /// Character count of each message of a merged turn before any truncation (empty for a normal turn).
    var userPartLengths: [Int] {
        truncatedLengths.map { $0.userParts.isEmpty ? userParts.map(\.count) : $0.userParts }
            ?? userParts.map(\.count)
    }

    /// Character count of the block at `index` before any truncation.
    func contentLength(ofBlockAt index: Int) -> Int {
        if let lengths = truncatedLengths, index < lengths.blocks.count {
            return lengths.blocks[index]
        }
        guard index < blocks.count else { return 0 }
        return blocks[index].contentCharCount
    }
}

// MARK: - Block types

enum TurnBlock {
    case text(String)
    case toolCall(ToolCallData)
    case toolResult(ToolResultData)
    case resultSummary(ResultSummaryData)
    case errorMessage(String)
    case askQuestion(AskQuestionData)
    /// A daemon-authored marker between turns ("Model changed to Opus (from Sonnet) by
    /// you."): rendered inline, centred, in secondary text. Not a message.
    case note(String)
}

extension TurnBlock {

    /// Single-character code for this block's kind, used to build
    /// `ChatTurn.contentKey` and to key height estimation.
    var kindCode: String {
        switch self {
        case .text:          return "t"
        case .toolCall:      return "c"
        case .toolResult:    return "r"
        case .resultSummary: return "s"
        case .errorMessage:  return "e"
        case .askQuestion:   return "q"
        case .note:          return "n"
        }
    }

    /// False for blocks the daemon synthesises from the *live* stream but cannot
    /// reproduce when it re-reads the record from disk.
    ///
    /// `resultSummary` comes from a `result` line, and `errorMessage` from an
    /// unexpected child exit; neither appears in the stored session JSONL
    /// (`stream_json.rs` notes "stored JSONL has no `result` lines"). So the same
    /// turn has one block shape when watched live and another after a daemon
    /// restart re-parses it. Excluding them keeps `contentKey` stable across
    /// that boundary.
    var isDurable: Bool {
        switch self {
        case .resultSummary, .errorMessage: return false
        default:                            return true
        }
    }

    /// Approximate character count of the text this block renders. Drives height
    /// estimation.
    ///
    /// `utf8.count` rather than `count`: `String.count` walks the string to
    /// count graphemes, so this was O(bytes) and it runs on the streaming turn
    /// once per arriving block — making the cost of a token proportional to how
    /// much that turn had already emitted, i.e. quadratic within a single long
    /// turn. `utf8.count` is O(1) for a native string. It over-counts non-ASCII,
    /// which rounds height estimates up; the measured height replaces the
    /// estimate the moment the turn materializes anyway.
    var contentCharCount: Int {
        switch self {
        case .text(let s):          return s.utf8.count
        case .toolCall(let d):      return d.inputSummary.utf8.count
        case .toolResult(let d):    return d.content.utf8.count
        case .resultSummary:        return 0
        case .errorMessage(let m):  return m.utf8.count
        case .askQuestion(let d):   return d.question.utf8.count
        case .note(let text):       return text.utf8.count
        }
    }

    /// Whether `TurnHeightEstimator` needs this block's content length at all.
    /// A collapsed tool result costs one disclosure row however large it is, so
    /// measuring a 256 KB payload to render a fixed-height row is pure waste.
    var heightDependsOnContentLength: Bool {
        switch self {
        case .toolCall, .resultSummary:   return false
        case .toolResult(let d):          return d.isError
        default:                          return true
        }
    }

    /// Rough uncompressed size of this block's payload, in bytes. Used by
    /// `TranscriptDiagnostics`.
    var payloadByteCount: Int {
        switch self {
        case .text(let s):          return s.utf8.count
        case .toolCall(let d):      return d.inputSummary.utf8.count + d.inputFull.utf8.count
        case .toolResult(let d):    return d.content.utf8.count
        case .resultSummary:        return 0
        case .errorMessage(let m):  return m.utf8.count
        case .note(let text):       return text.utf8.count
        case .askQuestion(let d):
            return d.question.utf8.count + d.header.utf8.count
                + d.options.reduce(0) { $0 + $1.label.utf8.count + $1.description.utf8.count }
        }
    }
}

struct ToolCallData {
    let toolName:     String
    var inputSummary: String   // one-liner for the collapsed row
    var inputFull:    String   // pretty JSON for possible expansion

    // Facts the daemon sends alongside the call (all absent from an older daemon).
    // `TurnPayloadStore.skeleton` keeps every one of them: only `inputFull` is bulky.

    /// The CLI's `tool_use.id`: a call's durable identity, the same live and after a
    /// daemon restart.
    var toolUseId: String? = nil
    /// The Agent/Task call this call was made under, when a subagent made it (`"?"` when
    /// the daemon knew it was a subagent's but not whose).
    var parentToolUseId: String? = nil
    /// The file a Read/Write/Edit/MultiEdit/NotebookEdit call works on, in full.
    var target: String? = nil
    /// When the call was made. Nil when the daemon could not say.
    var startedAt: Date? = nil
    /// When the call's result arrived. Set only by `ToolCompletionFolding`, from the empty
    /// successful result the daemon sends for a quiet call (`mkdir`, `git add`): that
    /// result is folded into the call rather than appended as a block.
    var finishedAt: Date? = nil
    /// The call finished with an empty successful result (see `finishedAt`).
    var finishedQuietly: Bool = false

    /// The complete command for a Bash call, decoded from `inputFull` (the daemon
    /// truncates `inputSummary` to 80 chars). Anything that is not a Bash call, or
    /// whose input does not decode, falls back to the visible summary.
    var fullCommand: String {
        guard toolName == "Bash",
              let data = inputFull.data(using: .utf8),
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let command = obj["command"] as? String
        else { return inputSummary }
        return command
    }
}

struct ToolResultData {
    var content: String
    let isError: Bool
    /// The `tool_use_id` of the call this result answers.
    var toolUseId: String? = nil
    /// The Agent/Task call this result belongs to, when it came from a subagent.
    var parentToolUseId: String? = nil
    /// When the result arrived. Nil when the daemon could not say.
    var at: Date? = nil
}

/// Where a call's result went, as the transcript sees it: the one place the daemon's
/// empty successful results are dealt with.
///
/// The daemon now sends an empty successful result (`content: ""`) so a client can tell a
/// quiet call that finished from one that is still running. Rendering one would add a
/// blank row to every transcript, so it is **folded into its call** (`finishedAt`,
/// `finishedQuietly`) and never appended: a turn's block array is exactly what it was
/// before the daemon sent them. Errors, even with empty content, and any result with
/// content are appended as always.
enum ToolCompletionFolding {

    /// What `fold` did with a block.
    enum Outcome: Equatable {
        /// Appended as a block of its own.
        case appended
        /// An empty successful result, folded into the call at this index (changed in place).
        case finishedCall(at: Int)
        /// An empty successful result with no call to finish: dropped, exactly as the daemon
        /// used to drop it.
        case dropped
    }

    /// Add `block` to `blocks`, or fold it into the call it finishes.
    @discardableResult
    static func fold(_ block: TurnBlock, into blocks: inout [TurnBlock]) -> Outcome {
        guard case .toolResult(let result) = block, result.isQuietSuccess else {
            blocks.append(block)
            return .appended
        }
        guard let id = result.toolUseId,
              let index = blocks.lastIndex(where: { $0.toolCall?.toolUseId == id }),
              case .toolCall(var call) = blocks[index]
        else { return .dropped }
        call.finishedAt = result.at
        call.finishedQuietly = true
        blocks[index] = .toolCall(call)
        return .finishedCall(at: index)
    }

    /// `fold`, answering only whether a block was appended. False only for an empty
    /// successful result, which never gets a block of its own.
    @discardableResult
    static func apply(_ block: TurnBlock, to blocks: inout [TurnBlock]) -> Bool {
        fold(block, into: &blocks) == .appended
    }
}

extension ToolResultData {
    /// An empty result that is not an error: the daemon's "this call finished, quietly".
    var isQuietSuccess: Bool { content.isEmpty && !isError }
}

extension TurnBlock {
    var toolCall: ToolCallData? {
        if case .toolCall(let d) = self { return d }
        return nil
    }
}

struct ResultSummaryData {
    let durationMs: Int
    let costUSD:    Double
    let isError:    Bool
    /// The operator pressed Stop. The CLI reports an interrupted turn as an error
    /// result; this keeps it from rendering as a failure.
    var interrupted: Bool = false
}

/// Structured question extracted from an `AskUserQuestion` tool_use block.
/// Rendered as a native card with tappable option buttons instead of a
/// generic tool-call row + error result.
struct AskQuestionData {
    struct Option {
        let label:       String
        let description: String
        /// True when this is Perri's (or the agent's) recommended choice.
        /// Rendered as a "(recommended)" suffix on the option label.
        let recommended: Bool

        init(label: String, description: String, recommended: Bool = false) {
            self.label       = label
            self.description = description
            self.recommended = recommended
        }
    }
    let question:    String
    let header:      String
    let options:     [Option]
    let multiSelect: Bool
    /// The `AskUserQuestion` call's id (from the daemon). Nil for a `CONFIRM:` card, and from a
    /// daemon that does not send it: those stay interactive.
    var toolUseId: String? = nil
}

// MARK: - NDJSON parsing

extension TurnBlock {

    enum ParseResult {
        case sessionId(String)
        case blocks([TurnBlock])
    }

    /// Parse one NDJSON line from `claude --output-format stream-json`.
    static func parse(line: String) -> ParseResult? {
        guard
            let data = line.data(using: .utf8),
            let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any]
        else { return nil }

        switch json["type"] as? String ?? "" {

        case "system":
            guard let sid = json["session_id"] as? String else { return nil }
            return .sessionId(sid)

        // Note: sidechain filtering (isSidechain:true user events from sub-agent
        // prompts) is handled in the Rust daemon parser (parse_user_event). String-
        // content user events already yield nil here (content is not [[String:Any]]),
        // so no additional guard is needed in this path.
        case "assistant", "user":
            guard
                let msg     = json["message"] as? [String: Any],
                let content = msg["content"]  as? [[String: Any]]
            else { return nil }
            // expandConfirm splits any text block that contains a CONFIRM: line into
            // (optional leading text) + askQuestion card + (optional trailing text).
            let blocks = content.compactMap { parseContentBlock($0) }.flatMap { expandConfirm($0) }
            return blocks.isEmpty ? nil : .blocks(blocks)

        case "result":
            let dur     = json["duration_ms"] as? Int    ?? 0
            let cost    = json["total_cost_usd"] as? Double ?? 0
            let isError = json["is_error"]    as? Bool   ?? false
            return .blocks([.resultSummary(ResultSummaryData(
                durationMs: dur, costUSD: cost, isError: isError
            ))])

        default:
            return nil
        }
    }

    // MARK: Content block parsing

    private static func parseContentBlock(_ b: [String: Any]) -> TurnBlock? {
        switch b["type"] as? String ?? "" {

        case "text":
            let t = (b["text"] as? String ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            return t.isEmpty ? nil : .text(t)

        case "tool_use":
            let name  = b["name"]  as? String        ?? "Tool"
            let input = b["input"] as? [String: Any] ?? [:]

            // AskUserQuestion: parse into a structured card instead of a generic tool row.
            // The claude CLI can't surface interactive UI in streaming mode, so we intercept
            // the input JSON and render it natively ourselves.
            if name == "AskUserQuestion", let card = parseAskQuestion(input) {
                return .askQuestion(card)
            }

            return .toolCall(ToolCallData(
                toolName:     name,
                inputSummary: summarize(name: name, input: input),
                inputFull:    prettyJSON(input)
            ))

        case "tool_result":
            let isError = b["is_error"] as? Bool ?? false
            var text    = ""
            if let s = b["content"] as? String {
                text = s
            } else if let arr = b["content"] as? [[String: Any]] {
                text = arr.compactMap { $0["text"] as? String }.joined(separator: "\n")
            }
            // Suppress the "Answer questions?" error that AskUserQuestion always returns
            // in non-interactive (streaming) mode — it's noise; the card handles the UX.
            if isError && text.trimmingCharacters(in: .whitespaces) == "Answer questions?" {
                return nil
            }
            // Skip empty successful results — they're just ACKs
            guard !text.isEmpty || isError else { return nil }
            return .toolResult(ToolResultData(content: text, isError: isError))

        default:
            return nil
        }
    }

    /// Extract a structured `AskQuestionData` from an `AskUserQuestion` input dict.
    /// Returns nil if the input doesn't match the expected schema.
    private static func parseAskQuestion(_ input: [String: Any]) -> AskQuestionData? {
        guard
            let questions = input["questions"] as? [[String: Any]],
            let first     = questions.first,
            let question  = first["question"] as? String,
            !question.isEmpty
        else { return nil }

        let header      = first["header"]      as? String ?? ""
        let multiSelect = first["multiSelect"] as? Bool   ?? false
        let rawOptions  = first["options"]     as? [[String: Any]] ?? []
        let options: [AskQuestionData.Option] = rawOptions.compactMap { opt in
            guard let label = opt["label"] as? String, !label.isEmpty else { return nil }
            let desc = opt["description"] as? String ?? ""
            return AskQuestionData.Option(label: label, description: desc)
        }

        return AskQuestionData(
            question:    question,
            header:      header,
            options:     options,
            multiSelect: multiSelect
        )
    }

    // MARK: CONFIRM: line parsing

    /// If a text block contains one or more `CONFIRM:{json}` lines (emitted by the
    /// submit-review skill instead of the unsupported `AskUserQuestion` tool), split
    /// the block into: leading text • askQuestion card • trailing text.
    private static func expandConfirm(_ block: TurnBlock) -> [TurnBlock] {
        guard case .text(let t) = block else { return [block] }

        let lines   = t.components(separatedBy: "\n")
        var result: [TurnBlock] = []
        var pending: [String]   = []
        var didSplit             = false

        let backticks = CharacterSet(charactersIn: "`")
        for line in lines {
            // Tolerate agents wrapping the directive in markdown code
            // formatting — e.g. `CONFIRM:{…}` or ```CONFIRM:{…}``` — by stripping
            // surrounding backticks before matching. Without this the directive
            // renders as a raw code span instead of an interactive dialog.
            let trimmed = line
                .trimmingCharacters(in: .whitespaces)
                .trimmingCharacters(in: backticks)
                .trimmingCharacters(in: .whitespaces)
            if trimmed.hasPrefix("CONFIRM:") {
                // Flush any preceding text as its own block
                let pre = pending.joined(separator: "\n")
                    .trimmingCharacters(in: .whitespacesAndNewlines)
                if !pre.isEmpty { result.append(.text(pre)) }
                pending = []

                // Parse the JSON that follows the prefix (strip any trailing
                // backticks/space that survived the unwrap).
                let jsonStr = String(trimmed.dropFirst("CONFIRM:".count))
                    .trimmingCharacters(in: backticks)
                    .trimmingCharacters(in: .whitespaces)
                if let data = jsonStr.data(using: .utf8),
                   let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                   let card = parseConfirmJSON(json) {
                    result.append(.askQuestion(card))
                    didSplit = true
                }
                // If JSON is malformed, the line is silently dropped (not shown to user)
            } else {
                pending.append(line)
            }
        }

        // Flush remaining text
        let tail = pending.joined(separator: "\n")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        if !tail.isEmpty { result.append(.text(tail)) }

        // If nothing was split, return original block unchanged
        return didSplit ? result : [block]
    }

    /// Parse the compact JSON object emitted by the submit-review skill's CONFIRM: line.
    /// Keys: "q" (question), "h" (header), "opts" (array of {"l": label, "d": description,
    /// "r": recommended — optional bool marking Perri's recommended option}).
    private static func parseConfirmJSON(_ json: [String: Any]) -> AskQuestionData? {
        let question = json["q"] as? String ?? ""
        let header   = json["h"] as? String ?? ""
        let rawOpts  = json["opts"] as? [[String: Any]] ?? []
        let options: [AskQuestionData.Option] = rawOpts.compactMap { opt in
            guard let label = opt["l"] as? String, !label.isEmpty else { return nil }
            return AskQuestionData.Option(
                label:       label,
                description: opt["d"] as? String ?? "",
                recommended: opt["r"] as? Bool ?? false)
        }
        guard !question.isEmpty || !options.isEmpty else { return nil }
        return AskQuestionData(question: question, header: header,
                               options: options, multiSelect: false)
    }

    // MARK: Input summarisation

    private static func summarize(name: String, input: [String: Any]) -> String {
        switch name {
        case "Read":
            return (input["file_path"] as? String).map { shortName($0) } ?? ""
        case "Write", "Edit", "MultiEdit":
            return (input["file_path"] as? String).map { shortName($0) } ?? ""
        case "Bash":
            return String((input["command"] as? String ?? "").prefix(80))
        case "Grep":
            return "pattern: \(input["pattern"] as? String ?? "")"
        case "Glob":
            return input["pattern"] as? String ?? ""
        case "WebFetch":
            return input["url"] as? String ?? ""
        case "Agent":
            return (input["description"] as? String).map { String($0.prefix(60)) } ?? "subagent"
        case "TodoWrite":
            return "update todos"
        default:
            return input.values.compactMap { $0 as? String }.first.map { String($0.prefix(80)) } ?? ""
        }
    }

    private static func shortName(_ path: String) -> String {
        (path as NSString).lastPathComponent
    }

    private static func prettyJSON(_ dict: [String: Any]) -> String {
        guard
            let data = try? JSONSerialization.data(withJSONObject: dict,
                                                    options: [.prettyPrinted, .sortedKeys]),
            let str  = String(data: data, encoding: .utf8)
        else { return "{}" }
        return str
    }
}
