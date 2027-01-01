// NostromoKit — ComplicationState.swift
//
// What the watch's complication shows, made from `summary.json` and the clock. Pure. It holds a number, a
// state and a flag and nothing else, so no name can reach a watch face.
//
//   - Stale at 30 minutes (a background wake is asked for about every 15). Unknown ("–") with no summary, after an hour, or when the summary says unknown.
//     Unknown is never "0" and never all clear.
//   - Red and amber carry a number only when it is above 0; red can stand for something the count leaves out.
//   - The boundaries are inclusive, so a timeline entry dated at one of them is already past it.

import Foundation

public enum ComplicationShape: Equatable, Sendable {
    /// Red.
    case filled
    /// Amber.
    case outline
    /// Quiet.
    case dashed
}

public enum ComplicationState: Equatable, Sendable {
    case unknown
    case value(count: Int?, state: NeedsYouState, stale: Bool)

    public static let staleAfter: TimeInterval = 1800
    public static let unknownAfter: TimeInterval = 3600
    /// The widget's `kind`, for reloading it.
    public static let widgetKind = "NostromoNeedsYou"

    public static func make(_ summary: WidgetSummary?, now: Date) -> ComplicationState {
        guard let summary else { return .unknown }
        let age = now.timeIntervalSince(asOf(summary))
        guard age < unknownAfter else { return .unknown }
        let count: Int?
        switch summary.state {
        case .unknown:
            return .unknown
        case .red, .amber:
            count = summary.count.flatMap { $0 > 0 ? $0 : nil }
        case .quiet:
            guard let quiet = summary.count else { return .unknown }
            count = quiet
        }
        return .value(count: count, state: summary.state, stale: age >= staleAfter)
    }

    /// What to draw beside the marker; `nil` for the marker alone.
    public var text: String? {
        switch self {
        case .unknown: return "–"
        case .value(let count, _, _): return count.map { String($0) }
        }
    }

    public var shape: ComplicationShape? {
        guard case .value(_, let state, _) = self else { return nil }
        switch state {
        case .red: return .filled
        case .amber: return .outline
        case .quiet: return .dashed
        case .unknown: return nil
        }
    }

    public var isStale: Bool {
        guard case .value(_, _, let stale) = self else { return false }
        return stale
    }

    /// The only words the complication may add.
    public var phrase: String? {
        guard case .value(_, let state, _) = self else { return nil }
        switch state {
        case .red: return "Needs you"
        case .amber: return "Waiting"
        case .quiet: return "Nothing waiting"
        case .unknown: return nil
        }
    }

    public var accessibilityLabel: String {
        "Nostromo: " + spoken + (isStale ? ", may be out of date" : "")
    }

    /// For the Smart Stack: higher when red.
    public var relevance: Float {
        guard case .value(_, let state, _) = self else { return 0 }
        switch state {
        case .red: return 100
        case .amber: return 50
        case .quiet: return 10
        case .unknown: return 0
        }
    }

    /// When what is shown changes without any new data.
    public static func timelineDates(asOf: Date) -> [Date] {
        [asOf.addingTimeInterval(staleAfter), asOf.addingTimeInterval(unknownAfter)]
    }

    /// Now, then each later instant at which what is shown changes.
    public static func timeline(_ summary: WidgetSummary?, now: Date) -> [(date: Date, state: ComplicationState)] {
        let current = make(summary, now: now)
        guard let summary, current != .unknown else { return [(now, current)] }
        let later = timelineDates(asOf: asOf(summary)).filter { $0 > now }
        return [(now, current)] + later.map { ($0, make(summary, now: $0)) }
    }

    // MARK: - Private

    private static func asOf(_ summary: WidgetSummary) -> Date {
        Date(timeIntervalSince1970: Double(summary.asOfMs) / 1000)
    }

    private var spoken: String {
        guard case .value(let count, let state, _) = self else { return "not checked recently" }
        switch state {
        case .red:
            guard let count else { return "needs you" }
            return count == 1 ? "1 needs you" : "\(count) need you"
        case .amber:
            return count.map { "\($0) waiting" } ?? "waiting"
        case .quiet:
            return "nothing needs you"
        case .unknown:
            return "not checked recently"
        }
    }
}
