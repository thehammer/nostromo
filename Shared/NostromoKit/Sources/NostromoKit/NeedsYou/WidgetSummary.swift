// NostromoKit — WidgetSummary.swift
//
// What the watch's complication is told: a count, a state and a time, never a name. The watch app writes
// it to `summary.json` in its app group after each successful refresh; the widget reads it.

import Foundation

public struct WidgetSummary: Codable, Equatable, Sendable {
    public static let fileName = "summary.json"
    /// The watch app's and its complication's shared container.
    public static let watchAppGroup = "group.com.hammer.nostromo.ios.watch"

    /// `nil` when unknown: draw no number, never "0".
    public let count: Int?
    public let state: NeedsYouState
    /// The snapshot's `as_of_ms`.
    public let asOfMs: Int64

    public init(count: Int?, state: NeedsYouState, asOfMs: Int64) {
        self.count = count
        self.state = state
        self.asOfMs = asOfMs
    }

    enum CodingKeys: String, CodingKey {
        case count, state
        case asOfMs = "as_of_ms"
    }

    /// The summary in `directory`, or `nil` when there is none that can be read.
    public static func read(from directory: URL) -> WidgetSummary? {
        guard let data = try? Data(contentsOf: directory.appendingPathComponent(fileName)) else { return nil }
        return try? JSONDecoder().decode(WidgetSummary.self, from: data)
    }
}
