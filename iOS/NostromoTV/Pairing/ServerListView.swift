// The unpaired TV's first screen: the Nostromo servers Bonjour finds, by name. One server: straight on.
// No text entry: the TV picks from what it sees.

import NostromoKit
import SwiftUI

struct ServerListView: View {
    @StateObject private var discovery = DaemonDiscovery(settleInterval: 1.5, timeout: 8)
    let onChoose: (TvServer) -> Void

    var body: some View {
        VStack(spacing: 40) {
            Text("Pair this Apple TV")
                .font(.system(size: 76, weight: .bold))
            switch discovery.state {
            case .idle, .browsing:
                Text("Looking for your Nostromo server…")
                    .font(.system(size: 44)).foregroundStyle(.secondary)
            case .none:
                Text("No Nostromo server found on this network.")
                    .font(.system(size: 44)).foregroundStyle(.secondary)
                Button("Look again") { discovery.start() }
            case .found(let daemons):
                ForEach(daemons) { daemon in
                    Button(daemon.name) { onChoose(Self.server(for: daemon)) }
                        .font(.system(size: 44))
                }
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Color.black.ignoresSafeArea())
        .onAppear { discovery.start() }
        .onDisappear { discovery.stop() }
        .task(id: discovery.daemons.map(\.id)) {
            // One server, still the only one after the browse settles: go straight on.
            guard discovery.daemons.count == 1, let only = discovery.daemons.first else { return }
            try? await Task.sleep(nanoseconds: UInt64(discovery.settleInterval * 1_000_000_000))
            guard !Task.isCancelled, discovery.daemons.count == 1 else { return }
            onChoose(Self.server(for: only))
        }
    }

    private static func server(for daemon: DiscoveredDaemon) -> TvServer {
        TvServer(host: daemon.hostName, port: daemon.devicePort)
    }
}
