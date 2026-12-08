// THROWAWAY SPIKE — never merged. Watch probe for facts only real hardware can show.
import SwiftUI

@main
struct ProbeApp: App {
    @StateObject private var store = ProbeStore.shared
    init() { WatchLink.shared.activate() }

    var body: some Scene {
        WindowGroup {
            NavigationStack {
                List {
                    NavigationLink("Reach (HTTP)") { ReachProbeView() }
                    NavigationLink("Relay (iPhone)") { RelayProbeView() }
                    NavigationLink("Wrist") { WristProbeView() }
                    NavigationLink("Keys") { KeyProbeView() }
                    Button("Send results to iPhone") {
                        store.results.device = DeviceProbe.collect()
                        store.send()
                    }
                    if !store.sendStatus.isEmpty { Text(store.sendStatus).font(.footnote) }
                    Text("reach \(store.results.reach.count) relay \(store.results.relay.count) wrist \(store.results.wrist.count) keys \(store.results.keys.count)")
                        .font(.footnote)
                }.navigationTitle("Probe")
            }
        }
    }
}
