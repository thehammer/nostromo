// The Apple TV app: a read-only wall. Pairing (TA2): a credential in the Keychain → the wall placeholder
// (TA3 replaces it); none → find a server, show a code and its key, wait for approval on the primary.
// The TV never holds an Act key, never registers for push and never sends a state-changing verb:
// NostromoKit does not compile those for tvOS (`TvOSSurfaceTests`). It sends only through `TvHttpClient`
// (HTTP routes, never a `ClientMsg`) and never rotates its token.

import NostromoKit
import SwiftUI

@main
struct NostromoTVApp: App {
    var body: some Scene {
        WindowGroup {
            TvRootView()
                .preferredColorScheme(.dark)
        }
    }
}

struct TvRootView: View {
    @StateObject private var session = TvPairedSession(credentials: KeychainDeviceCredentialStore(),
                                                      addresses: UserDefaultsTvServerAddressStore())

    var body: some View {
        switch session.state {
        case .paired(let name):
            WallPlaceholderView(session: session, primaryName: name)
        case .noLongerPaired:
            NotPairedView { session.acknowledgeNoLongerPaired() }
        case .unpaired:
            PairingRoot(session: session)
        }
    }
}

/// Server list, then the code. Owns the flow so "Start again" returns to the list.
private struct PairingRoot: View {
    @ObservedObject var session: TvPairedSession
    @StateObject private var flow = TvPairingFlow(credentials: KeychainDeviceCredentialStore(),
                                                  addresses: UserDefaultsTvServerAddressStore(),
                                                  deviceName: "Apple TV")
    @State private var chosen: String?

    var body: some View {
        Group {
            if let chosen, flow.state != .browsing {
                PairingCodeView(flow: flow, serverName: chosen) { session.refresh() }
            } else {
                ServerListView { server in
                    chosen = TvPairingCopy.displayName(server.host.replacingOccurrences(of: ".local", with: ""))
                    Task { await flow.start(server: server) }
                }
            }
        }
    }
}

/// Stands in for the wall (TA3).
private struct WallPlaceholderView: View {
    @ObservedObject var session: TvPairedSession
    let primaryName: String

    var body: some View {
        NavigationStack {
            VStack(spacing: 40) {
                Text("Nostromo").font(.system(size: 76, weight: .bold))
                Text("Paired with \(primaryName)").font(.system(size: 56)).foregroundStyle(.secondary)
                NavigationLink("Settings") { TvSettingsView(session: session, primaryName: primaryName) }
                    .font(.system(size: 44))
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Color.black.ignoresSafeArea())
        }
    }
}
