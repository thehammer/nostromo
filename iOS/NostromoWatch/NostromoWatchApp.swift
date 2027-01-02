// Nostromo watchOS — NostromoWatchApp.swift
//
// The Apple Watch app: its own device (View tier), paired through the iPhone, never connecting to the
// primary itself. Not paired -> PairingView; paired or removed -> NeedsYouListView; can't tell yet (the
// watch is locked) -> a line asking to unlock it.

import SwiftUI
import NostromoKit

@main
struct NostromoWatchApp: App {
    @StateObject private var model = WatchAppModel.shared

    var body: some Scene {
        WindowGroup {
            RootView(pairing: model.pairing)
                .environmentObject(model)
        }
        .backgroundTask(.appRefresh(WatchAppModel.refreshIdentifier)) {
            await WatchAppModel.shared.backgroundRefresh()
        }
        // The phone's deliveries (its snapshot, or its wake): not over until they are applied.
        .backgroundTask(.watchConnectivity) {
            await WatchAppModel.shared.connectivityWake()
        }
    }
}

private struct RootView: View {
    @EnvironmentObject var model: WatchAppModel
    @ObservedObject var pairing: WatchPairingModel
    @Environment(\.scenePhase) private var scenePhase

    var body: some View {
        NavigationStack {
            switch pairing.state {
            case .paired, .removed:
                NeedsYouListView(pairing: pairing)
            case .unknown:
                // The credential can't be read yet: neither a list nor a pairing screen.
                Text(WatchPairingCopy.unlockToContinue)
                    .multilineTextAlignment(.center)
                    .onAppear { model.becameActive() }
            default:
                PairingView(pairing: pairing)
            }
        }
        .onChange(of: scenePhase) { _, phase in
            if phase == .active { model.becameActive() }
            if phase == .background { model.scheduleBackgroundRefresh() }
        }
        .sheet(item: $model.openOnPhone) { request in
            OpenOnPhoneView(host: request.host)
        }
    }
}

/// What a mirrored "Answer…" or "Deny" shows: nothing was sent.
private struct OpenOnPhoneView: View {
    let host: String?

    var body: some View {
        VStack(spacing: 8) {
            Image(systemName: "iphone")
                .font(.title2)
            Text(WatchPairingCopy.openOnPhone)
                .font(.headline)
            if let host {
                Text(host)
                    .foregroundStyle(.secondary)
            }
        }
        .multilineTextAlignment(.center)
    }
}
