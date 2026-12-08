// THROWAWAY SPIKE — never merged. Fact 6: WCSession.sendMessage wakes the locked phone.
import SwiftUI
import WatchConnectivity

/// Owns the watch's WCSession; receives the primary's address from the phone.
final class WatchLink: NSObject, ObservableObject, WCSessionDelegate {
    static let shared = WatchLink()
    @Published var host = ""
    @Published var port = "8443"
    @Published var reachable = false

    func activate() {
        guard WCSession.isSupported() else { return }
        WCSession.default.delegate = self
        WCSession.default.activate()
    }

    func session(_ s: WCSession, activationDidCompleteWith state: WCSessionActivationState, error: Error?) {
        apply(s.receivedApplicationContext)
        DispatchQueue.main.async { self.reachable = s.isReachable }
    }

    func sessionReachabilityDidChange(_ s: WCSession) {
        DispatchQueue.main.async { self.reachable = s.isReachable }
    }

    func session(_ s: WCSession, didReceiveApplicationContext ctx: [String: Any]) { apply(ctx) }

    private func apply(_ ctx: [String: Any]) {
        DispatchQueue.main.async {
            if let h = ctx["host"] as? String, !h.isEmpty { self.host = h }
            if let p = ctx["port"] as? String, !p.isEmpty { self.port = p }
        }
    }
}

struct RelayProbeView: View {
    @ObservedObject var store = ProbeStore.shared
    @ObservedObject var link = WatchLink.shared
    @State private var busy = false
    @State private var last = ""

    var body: some View {
        List {
            Text("isReachable: \(link.reachable ? "yes" : "no")")
            Button(busy ? "Waiting…" : "Ask iPhone") {
                busy = true
                let before = WCSession.default.isReachable
                let start = Date()
                let msg: [String: Any] = ["probe": "reach", "host": link.host, "port": link.port]
                func finish(reply: [String: String], error: String?) {
                    DispatchQueue.main.async {
                        let ms = Int(Date().timeIntervalSince(start) * 1000)
                        store.results.relay.append(RelayRun(isReachableBefore: before, roundTripMs: ms, reply: reply, error: error))
                        last = "\(ms)ms \(error ?? reply.map { "\($0.key)=\($0.value)" }.sorted().joined(separator: " "))"
                        busy = false
                    }
                }
                WCSession.default.sendMessage(msg, replyHandler: { reply in
                    finish(reply: reply.mapValues { "\($0)" }, error: nil)
                }, errorHandler: { err in
                    finish(reply: [:], error: "\((err as NSError).domain) \((err as NSError).code) \(err.localizedDescription)")
                })
            }.disabled(busy)
            if !last.isEmpty { Text(last).font(.footnote) }
        }.navigationTitle("Relay")
    }
}
