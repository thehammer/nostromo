// Nostromo watchOS — StatusView.swift
//
// Paired: "Paired", the primary's name, and "iPhone not reachable" whenever WatchConnectivity says so
// (never a stale "connected"). Removed: the primary no longer knows this watch; its token is gone. Host
// counts and the needs-you list come with the relay and list jobs.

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
                    if !model.phoneReachable {
                        Label(WatchPairingCopy.phoneNotReachable, systemImage: "iphone.slash")
                            .font(.footnote)
                            .foregroundStyle(.orange)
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
