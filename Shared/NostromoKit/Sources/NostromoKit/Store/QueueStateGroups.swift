// NostromoKit — QueueStateGroups.swift
//
// The phone's queue the way the Mac's Mother pane shows it, condensed: merged rows grouped by state
// in the Mac's fixed order, each row with a small presentation value (label, SF Symbol, colour role,
// status line). Pure: no SwiftUI.
//
// The Mac's rules, copied (its grouping lives in the macOS target on the Mac's own `MotherJob`, so it
// cannot be shared; `QueueStateGroupsTests` pins `stateOrder` against `macOS/.../MotherJobGrouping.swift`):
//   - order awaiting, running, queued, ready, failed, succeeded, cancelled, then unknown states;
//   - one group per state; a job inside it is newest first by `startedAt ?? createdAt`, then by id;
//   - finished jobs are never hidden, collapsed or aged out: they stay until archived on the Mac.
// Phone differences: a leading "Needs you" group (existing behaviour); a "Sessions" group; every
// unknown state is one "Other" group rather than a group named by an arbitrary wire string.
//
// A work host's metadata-only row has no `job` or `session`, so its presentation can only use the
// fixed phrases already in its row: nothing is invented (same rule as the merged queue).

import Foundation

public enum QueueGroupID: String, Equatable, CaseIterable, Sendable {
    case needsYou, awaiting, running, sessions, queued, ready, failed, succeeded, cancelled, other
}

/// What colour a state means; the view maps a role to a semantic colour. Never the only signal:
/// every presentation also carries a label and a symbol.
public enum QueueColorRole: Equatable, Sendable {
    case attention, active, waiting, success, failure, neutral
}

public struct QueueRowPresentation: Equatable, Sendable {
    public let stateLabel: String
    public let symbol: String
    public let colorRole: QueueColorRole
    /// A running row shows a small activity indicator.
    public let showsActivity: Bool
    /// The second line: Mother's status line, a held reason, or today's footnote.
    public let statusLine: String?
}

public struct QueueStateGroup: Identifiable, Equatable {
    public let kind: QueueGroupID
    public let title: String
    public let rows: [MergedQueueRow]
    public var id: String { kind.rawValue }
    public var count: Int { rows.count }
}

public enum QueueStateGroups {
    /// The Mac's `MotherJobGrouping.stateOrder`.
    public static let stateOrder = ["awaiting", "running", "ready", "queued", "failed", "succeeded", "cancelled"]

    /// Display order: Needs you first, then the Mac's order with Sessions after Running, Other last.
    public static let groupOrder: [QueueGroupID] =
        [.needsYou, .awaiting, .running, .sessions, .ready, .queued, .failed, .succeeded, .cancelled, .other]

    static let titles: [QueueGroupID: String] = [
        .needsYou: "Needs you", .awaiting: "Held", .running: "Running", .sessions: "Sessions",
        .queued: "Queued", .ready: "Ready", .failed: "Failed", .succeeded: "Done",
        .cancelled: "Cancelled", .other: "Other",
    ]

    /// Empty groups are left out.
    public static func groups(from rows: [MergedQueueRow]) -> [QueueStateGroup] {
        var buckets: [QueueGroupID: [MergedQueueRow]] = [:]
        for row in rows { buckets[group(for: row), default: []].append(row) }
        return groupOrder.compactMap { kind in
            guard let members = buckets[kind], !members.isEmpty else { return nil }
            return QueueStateGroup(kind: kind, title: titles[kind] ?? "Other", rows: members.sorted(by: newestFirst))
        }
    }

    public static func group(for row: MergedQueueRow) -> QueueGroupID {
        if row.needsYou { return .needsYou }
        switch row.kind {
        case .session: return .sessions
        case .decision, .approval, .perriDecision: return .needsYou
        case .job:
            guard let state = row.jobState, let kind = QueueGroupID(rawValue: state),
                  stateOrder.contains(state) else { return .other }
            return kind
        }
    }

    public static func presentation(for row: MergedQueueRow) -> QueueRowPresentation {
        let line = statusLine(for: row)
        switch row.kind {
        case .decision, .approval, .perriDecision:
            return QueueRowPresentation(stateLabel: "Needs you", symbol: "hand.raised.fill",
                                        colorRole: .attention, showsActivity: false, statusLine: line)
        case .session:
            return sessionPresentation(row, line: line)
        case .job:
            if row.needsYou {
                return QueueRowPresentation(stateLabel: "Needs you", symbol: "exclamationmark.circle.fill",
                                            colorRole: .attention, showsActivity: false, statusLine: line)
            }
            let (label, symbol, role) = jobStyle(row.jobState)
            return QueueRowPresentation(stateLabel: label, symbol: symbol, colorRole: role,
                                        showsActivity: row.jobState == "running", statusLine: line)
        }
    }

    // MARK: - Private

    private static func jobStyle(_ state: String?) -> (String, String, QueueColorRole) {
        switch state {
        case "running":   return ("Running", "play.circle.fill", .active)
        case "awaiting":  return ("Held", "pause.circle.fill", .attention)
        case "queued":    return ("Queued", "clock.fill", .waiting)
        case "ready":     return ("Ready", "clock.fill", .waiting)
        case "failed":    return ("Failed", "xmark.octagon.fill", .failure)
        case "succeeded": return ("Done", "checkmark.circle.fill", .success)
        case "cancelled": return ("Cancelled", "slash.circle.fill", .neutral)
        default:          return ("Unknown state", "questionmark.circle", .neutral)
        }
    }

    /// The same four states and symbols the Focuses tab's badge uses.
    private static func sessionPresentation(_ row: MergedQueueRow, line: String?) -> QueueRowPresentation {
        guard let session = row.session else {
            return QueueRowPresentation(stateLabel: "Session", symbol: "circle.dashed", colorRole: .neutral,
                                        showsActivity: false, statusLine: line)
        }
        let (label, symbol, role, busy): (String, String, QueueColorRole, Bool)
        switch session.state {
        case .idle:               (label, symbol, role, busy) = ("Idle", "checkmark.circle", .success, false)
        case .midTurn:            (label, symbol, role, busy) = ("Working", "bolt.circle", .active, true)
        case .awaitingPermission: (label, symbol, role, busy) = ("Waiting for approval", "questionmark.circle", .attention, false)
        case .crashed:            (label, symbol, role, busy) = ("Crashed", "xmark.circle", .failure, false)
        }
        return QueueRowPresentation(stateLabel: label, symbol: symbol, colorRole: role,
                                    showsActivity: busy, statusLine: line)
    }

    private static func statusLine(for row: MergedQueueRow) -> String? {
        if let job = row.job {
            if let line = clean(job.statusLine) { return line }
            if row.jobState == "awaiting", !row.needsYou, let paused = job.pausedReason {
                return ReasonPhrases.reason(pausedReason: paused, activity: job.crew.activity)
            }
        }
        if row.kind == .approval, let status = row.statusLine {
            return [status, row.footnote].compactMap { $0 }.joined(separator: " · ")
        }
        return row.footnote
    }

    private static func clean(_ text: String?) -> String? {
        guard let text else { return nil }
        let oneLine = text.split(whereSeparator: \.isNewline).joined(separator: " ")
            .trimmingCharacters(in: .whitespaces)
        guard !oneLine.isEmpty else { return nil }
        return oneLine.count > 160 ? String(oneLine.prefix(160)) + "…" : oneLine
    }

    private static func newestFirst(_ a: MergedQueueRow, _ b: MergedQueueRow) -> Bool {
        switch (a.listDate, b.listDate) {
        case let (x?, y?) where x != y: return x > y
        case (_?, nil): return true
        case (nil, _?): return false
        default: return a.id < b.id
        }
    }
}
