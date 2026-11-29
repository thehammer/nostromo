// NostromoKit — HostedChatToolRow.swift
//
// A tool call paired with its result (by `tool_use_id`) as one expandable row: the collapsed line,
// the redacted input and output the row expands to, and whether the output was cut. Pure model for
// the chat view.

import Foundation

public struct HostedChatToolRow: Equatable {
    public let toolName: String
    /// "Bash · git status", plus " · Failed" when the result is an error.
    public let collapsedLine: String
    /// The call's redacted full input.
    public let inputText: String
    /// The result's redacted output; empty for a quiet success and while the call still runs.
    public let outputText: String
    public let isError: Bool
    /// The call has no result yet.
    public let isRunning: Bool
    /// The output ends with the "[truncated, full output on <host>]" marker, or is the "[output on <host>]" stand-in.
    public let outputTruncated: Bool
    public let target: String?

    public init(toolName: String, inputSummary: String, inputFull: String, target: String?,
                result: (content: String, isError: Bool)?, host: String) {
        self.toolName = toolName
        var line = ToolGroupSummary.header(for: FoldCall(name: toolName, target: target, inputSummary: inputSummary))
        let failed = result?.isError ?? false
        if failed { line += ToolGroupSummary.separator + "Failed" }
        collapsedLine = line
        inputText = inputFull
        outputText = result?.content ?? ""
        isError = failed
        isRunning = result == nil
        let output = result?.content ?? ""
        outputTruncated = output.hasSuffix(Self.truncationMarker(host: host)) || output == Self.standInOutput(host: host)
        self.target = target
    }

    /// What slice 1 puts in place of a result when the turn is too big to send whole.
    public static func standInOutput(host: String) -> String { "[output on \(host)]" }

    public static func truncationMarker(host: String) -> String { "[truncated, full output on \(host)]" }

    /// The rows of one turn, in order: each tool call with the result that answers it. A call whose
    /// id is unknown pairs with the next result that has no id.
    public static func rows(in turn: DaemonTurn, host: String) -> [HostedChatToolRow] {
        var results: [String: (String, Bool)] = [:]
        var anonymous: [(String, Bool)] = []
        for block in turn.blocks {
            guard case .toolResult(let content, let isError, let meta) = block else { continue }
            if let id = meta.toolUseId { results[id] = (content, isError) } else { anonymous.append((content, isError)) }
        }
        var rows: [HostedChatToolRow] = []
        for block in turn.blocks {
            guard case .toolCall(let name, let summary, let full, let meta) = block else { continue }
            let result: (content: String, isError: Bool)?
            if let id = meta.toolUseId { result = results[id].map { ($0.0, $0.1) } }
            else if !anonymous.isEmpty { let r = anonymous.removeFirst(); result = (r.0, r.1) }
            else { result = nil }
            rows.append(HostedChatToolRow(toolName: name, inputSummary: summary, inputFull: full,
                                          target: meta.target, result: result, host: host))
        }
        return rows
    }

    public static func == (a: HostedChatToolRow, b: HostedChatToolRow) -> Bool {
        a.toolName == b.toolName && a.collapsedLine == b.collapsedLine && a.inputText == b.inputText
            && a.outputText == b.outputText && a.isError == b.isError && a.isRunning == b.isRunning
            && a.outputTruncated == b.outputTruncated && a.target == b.target
    }
}
