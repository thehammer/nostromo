// NostromoKit — ComplicationReloader.swift
//
// Asks for the complication to be redrawn only when what it shows would change: WidgetKit allows a few
// dozen reloads a day. It remembers, in the app group, the summary it last asked with, and compares both
// as they read now, so one that has gone stale since counts as a change.

import Foundation

@MainActor
public final class ComplicationReloader {
    private static let rememberedFileName = "reloaded.json"

    private let directory: URL?
    private let now: () -> Date
    private let reload: () -> Void

    public init(directory: URL?, now: @escaping () -> Date = { Date() }, reload: @escaping () -> Void) {
        self.directory = directory
        self.now = now
        self.reload = reload
    }

    /// Call after `summary.json` was written or removed.
    public func update() {
        guard let directory else { return }
        let current = WidgetSummary.read(from: directory)
        let remembered = directory.appendingPathComponent(Self.rememberedFileName)
        let shown = (try? Data(contentsOf: remembered))
            .flatMap { try? JSONDecoder().decode(WidgetSummary.self, from: $0) }
        let date = now()
        guard ComplicationState.make(shown, now: date) != ComplicationState.make(current, now: date) else { return }
        if let current, let data = try? JSONEncoder().encode(current) {
            try? data.write(to: remembered, options: .atomic)
        } else {
            try? FileManager.default.removeItem(at: remembered)
        }
        reload()
    }
}
