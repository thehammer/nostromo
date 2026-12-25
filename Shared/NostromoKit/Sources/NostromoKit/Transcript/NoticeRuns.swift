// NostromoKit — NoticeRuns.swift
//
// Which Mother notice turns collapse into one card. A run is two or more consecutive turns that each
// carry a Mother job notice origin for the same single job, were not sent from a device, and (but for the
// last) draw no assistant items. The run is drawn as its last turn: that card shows the latest state and
// "N updates". The other turns stay in the list, with their ids, and draw nothing, so the scroll tail and
// the turn counts do not change. A turn with a reply is never hidden: it ends its run. The rule reads the
// daemon's origin, `sentFrom` and what the turn draws; never the turn's text.

import Foundation

public enum NoticeRuns {

    /// What one turn of the list draws.
    public enum Role: Equatable {
        /// As it always did (not part of a run).
        case plain
        /// Part of a run, not its last turn: kept in the list, draws nothing.
        case hidden
        /// The last turn of a run: draws the card for `updates`, every turn's items, oldest first.
        case card(updates: [[MotherNoticeItemWire]])
    }

    /// The role of each of `turns`, in order (same count).
    public static func roles(for turns: [HostedChatLayout.Turn]) -> [Role] {
        var roles = [Role](repeating: .plain, count: turns.count)
        var run: [(at: Int, items: [MotherNoticeItemWire])] = []
        var runJob: String?

        func close() {
            if run.count >= 2, let last = run.last {
                for entry in run.dropLast() { roles[entry.at] = .hidden }
                roles[last.at] = .card(updates: run.map { $0.items })
            }
            run = []
            runJob = nil
        }

        for (at, laidOut) in turns.enumerated() {
            guard let job = jobId(of: laidOut.turn), let items = items(of: laidOut.turn) else {
                close()
                continue
            }
            if job != runJob { close() }
            run.append((at, items))
            runJob = job
            // A turn that draws a reply is the end of its run.
            if !laidOut.items.isEmpty { close() }
        }
        close()
        return roles
    }

    private static func items(of turn: DaemonTurn) -> [MotherNoticeItemWire]? {
        guard turn.sentFrom == nil, case .motherJobNotice(let items)? = turn.origin, !items.isEmpty else { return nil }
        return items
    }

    /// The one job id every item of the turn names; nil for a turn that is not an eligible notice.
    private static func jobId(of turn: DaemonTurn) -> String? {
        guard let items = items(of: turn), let first = items.first?.jobId,
              items.allSatisfy({ $0.jobId == first }) else { return nil }
        return first
    }
}
