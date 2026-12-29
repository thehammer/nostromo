// NostromoKit — WatchListModel.swift
//
// The watch's list over time: it follows `WatchRelayTransport`'s snapshots, remembers the satellites it
// has heard of (so one that drops off is still named) and writes the complication's `summary.json` after
// each successful refresh. A failed refresh changes nothing: the last list stays. It sends nothing.

import Foundation
import Combine

/// How current the list is, and why not when it can't be.
public struct WatchFreshness: Equatable {
    /// When the list is from; `nil` while it is current.
    public let asOf: Date?
    public let problem: String?

    /// "as of" when the snapshot is over a minute old, and whenever anything is wrong, so a kept list is
    /// never passed off as current.
    @MainActor
    public static func make(lastSuccess: Date?, phoneReachable: Bool, status: WatchRelayTransport.Status,
                            now: Date) -> WatchFreshness {
        let problem = WatchRelayTransport.problemLine(phoneReachable: phoneReachable, status: status)
        let asOf = problem == nil ? WatchRelayTransport.asOf(lastSuccess: lastSuccess, now: now) : lastSuccess
        return WatchFreshness(asOf: asOf, problem: problem)
    }
}

@MainActor
public final class WatchListModel: ObservableObject {
    private nonisolated static let rosterFileName = "roster.json"

    @Published private var content: WatchSnapshotContent?

    private let transport: WatchRelayTransport
    private let primaryName: String
    private let directory: URL?
    private let onSummaryWritten: () -> Void
    private var roster = HostRoster()
    private var bag = Set<AnyCancellable>()

    /// `directory` holds the summary and the roster (the app passes its app group; `nil` keeps neither).
    public init(transport: WatchRelayTransport, primaryName: String, directory: URL?,
                onSummaryWritten: @escaping () -> Void = {}) {
        self.transport = transport
        self.primaryName = primaryName
        self.directory = directory
        self.onSummaryWritten = onSummaryWritten
        if let url = directory?.appendingPathComponent(Self.rosterFileName), let data = try? Data(contentsOf: url),
           let kept = try? JSONDecoder().decode(HostRoster.self, from: data) {
            roster = kept
        }
        // The transport sets `frames` before `lastSuccess`, on the main actor.
        transport.$lastSuccess
            .sink { [weak self] asOf in MainActor.assumeIsolated { self?.received(asOf: asOf) } }
            .store(in: &bag)
    }

    /// `nil` until a snapshot: never "nothing waiting" before one.
    public func needsYou(redacted: Bool, now: Date) -> WatchNeedsYou? {
        content.map {
            WatchNeedsYou.make(content: $0, primaryName: primaryName, roster: roster, redacted: redacted, now: now)
        }
    }

    /// The watch was removed or unpaired: drop the list, the summary and the hosts heard of.
    public func clear() {
        content = nil
        roster = HostRoster()
        Self.removeFiles(in: directory)
    }

    /// Removes what an earlier run kept in `directory`, for a watch that is no longer paired.
    public nonisolated static func removeFiles(in directory: URL?) {
        guard let directory else { return }
        for name in [WidgetSummary.fileName, rosterFileName] {
            try? FileManager.default.removeItem(at: directory.appendingPathComponent(name))
        }
    }

    private func received(asOf: Date?) {
        guard let asOf else {
            content = nil
            return
        }
        let content = WatchSnapshotContent(frames: transport.frames)
        if let hosts = content.hosts {
            roster.apply(hosts)
            write(roster, to: Self.rosterFileName)
        }
        self.content = content
        write(WidgetSummary(count: content.badge, state: content.state,
                            asOfMs: Int64((asOf.timeIntervalSince1970 * 1000).rounded())),
              to: WidgetSummary.fileName)
        onSummaryWritten()
    }

    private func write(_ value: some Encodable, to name: String) {
        guard let directory, let data = try? JSONEncoder().encode(value) else { return }
        try? data.write(to: directory.appendingPathComponent(name), options: .atomic)
    }
}
