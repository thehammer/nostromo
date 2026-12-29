// Nostromo watchOS — StatusView.swift
//
// Paired: "Paired", the primary's name, "as of <time>" once the last snapshot is over a minute old, and one
// line for what is wrong: "iPhone not reachable", "Can't reach Nostromo", "Secure connection needed" or
// "Too much to show here yet" (never a stale "connected").
// Removed: the primary no longer knows this watch; its token is gone. Host counts and the needs-you list
// come with the list job.

import SwiftUI
import NostromoKit

struct StatusView: View {
    @EnvironmentObject var model: WatchAppModel
    @ObservedObject var pairing: WatchPairingModel

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 8) {
                switch pairing.state {
                case .paired(let primaryName):
                    Label(WatchPairingCopy.paired, systemImage: "checkmark.circle")
                        .font(.headline)
                    Text(primaryName)
                        .foregroundStyle(.secondary)
                    if let transport = model.transport {
                        SnapshotStatusView(transport: transport, phoneReachable: model.phoneReachable)
                    }
                case .removed:
                    Text(WatchPairingCopy.removed)
                        .font(.headline)
                    Button(WatchPairingCopy.pairWithPhone) { pairing.acknowledgeRemoved() }
                default:
                    EmptyView()
                }
            }
        }
        .navigationTitle("Nostromo")
    }
}

/// How current the snapshot is, and why not when it can't be.
private struct SnapshotStatusView: View {
    @ObservedObject var transport: WatchRelayTransport
    let phoneReachable: Bool

    var body: some View {
        // Redrawn on a timer: a snapshot goes stale without anything changing.
        TimelineView(.periodic(from: .now, by: 15)) { context in
            VStack(alignment: .leading, spacing: 4) {
                if let asOf = WatchRelayTransport.asOf(lastSuccess: transport.lastSuccess, now: context.date) {
                    // A time alone would pass an old day's list off as today's.
                    let day: Date.FormatStyle.DateStyle =
                        Calendar.current.isDateInToday(asOf) ? .omitted : .abbreviated
                    Text("as of \(asOf.formatted(date: day, time: .shortened))")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                }
                if let problem = WatchRelayTransport.problemLine(phoneReachable: phoneReachable,
                                                                 status: transport.status) {
                    Label(problem, systemImage: "exclamationmark.triangle")
                        .font(.footnote)
                        .foregroundStyle(.orange)
                }
            }
        }
    }
}
