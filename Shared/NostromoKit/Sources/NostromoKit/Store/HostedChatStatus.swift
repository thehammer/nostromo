// NostromoKit — HostedChatStatus.swift
//
// The one line under a hosted chat's title: what the agent is doing, from the session state and
// the newest turn.

import Foundation

public enum HostedChatStatus {

    /// `waitingStallHost`: the host, when a tool-permission prompt waits on it (`ApprovalStall`); it
    /// takes precedence, since only the host can answer it. `hasOpenQuestion`: an open question a
    /// device may answer. "Waiting for you" is for the operator's own move: such a question, or
    /// (from a daemon that tells no stalls) a permission awaited or a decision pending.
    public static func statusText(state: SessionState?, turns: [DaemonTurn], hasPendingDecision: Bool,
                                  waitingStallHost: String? = nil, hasOpenQuestion: Bool = false) -> String? {
        if let waitingStallHost { return HostedChatCopy.waitingForApproval(waitingStallHost) }
        if hasOpenQuestion || state == .awaitingPermission || hasPendingDecision {
            return HostedChatCopy.waitingForYou
        }
        switch state {
        case .midTurn:
            if let name = runningToolName(in: turns) { return HostedChatCopy.runningTool(name) }
            return HostedChatCopy.thinking
        case .idle:    return HostedChatCopy.idle
        case .crashed: return HostedChatCopy.stopped
        case .awaitingPermission, nil: return nil
        }
    }

    /// The newest open turn ends on a tool call that has no result yet.
    private static func runningToolName(in turns: [DaemonTurn]) -> String? {
        guard let turn = turns.last(where: { !$0.isComplete }),
              case .toolCall(let name, _, _, _)? = turn.blocks.last else { return nil }
        return name
    }
}

/// A tool-permission prompt of the attached focus, as the host told it. Read-only.
public struct ApprovalStall: Equatable, Identifiable {
    public let stallId: String
    public let tool: String
    public let target: String
    public let state: StallState
    public var id: String { stallId }
}
