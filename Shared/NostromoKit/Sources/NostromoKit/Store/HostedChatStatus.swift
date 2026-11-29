// NostromoKit — HostedChatStatus.swift
//
// The one line under a hosted chat's title: what the agent is doing, from the session state and
// the newest turn.

import Foundation

public enum HostedChatStatus {

    public static func statusText(state: SessionState?, turns: [DaemonTurn], hasPendingDecision: Bool) -> String? {
        if state == .awaitingPermission || hasPendingDecision { return HostedChatCopy.waitingForYou }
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
