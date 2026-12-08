// THROWAWAY SPIKE — never merged. Facts 1 and 5: plain HTTP GET to the primary.
import SwiftUI

let reachConditions = ["home-phone-near", "home-wifi-phone-off",
                       "away-cellular-phone-near-vpn-on", "away-cellular-phone-near-vpn-off"]

final class MetricsCollector: NSObject, URLSessionTaskDelegate {
    var metrics: URLSessionTaskMetrics?
    func urlSession(_ session: URLSession, task: URLSessionTask, didFinishCollecting metrics: URLSessionTaskMetrics) {
        self.metrics = metrics
    }
}

enum ReachProbe {
    static func run(host: String, port: String, condition: String) async -> ReachRun {
        let urlString = "http://\(host):\(port)/"
        var run = ReachRun(condition: condition, url: urlString, elapsedMs: 0)
        guard let url = URL(string: urlString) else {
            run.errorDomain = "bad-url"; return run
        }
        var req = URLRequest(url: url)
        req.timeoutInterval = 5
        let collector = MetricsCollector()
        let session = URLSession(configuration: .ephemeral, delegate: collector, delegateQueue: nil)
        let start = Date()
        do {
            let (_, resp) = try await session.data(for: req)
            run.status = (resp as? HTTPURLResponse)?.statusCode
        } catch let e as URLError {
            run.errorCode = e.code.rawValue; run.errorDomain = NSURLErrorDomain
        } catch {
            run.errorCode = (error as NSError).code; run.errorDomain = (error as NSError).domain
        }
        run.elapsedMs = Int(Date().timeIntervalSince(start) * 1000)
        // Metrics are delivered just after completion.
        try? await Task.sleep(nanoseconds: 200_000_000)
        if let t = collector.metrics?.transactionMetrics.last {
            run.isProxyConnection = t.isProxyConnection
            run.isCellular = t.isCellular
            run.isConstrained = t.isConstrained
            run.isExpensive = t.isExpensive
            run.remoteAddress = t.remoteAddress
            run.localAddress = t.localAddress
            run.networkProtocolName = t.networkProtocolName
        }
        session.finishTasksAndInvalidate()
        return run
    }
}

struct ReachProbeView: View {
    @ObservedObject var store = ProbeStore.shared
    @ObservedObject var link = WatchLink.shared
    @AppStorage("probe.host2") private var host2 = ""
    @State private var condition = reachConditions[0]
    @State private var busy = false
    @State private var last = ""

    var body: some View {
        List {
            TextField("Host 1", text: $link.host)
            TextField("Host 2 (optional)", text: $host2)
            TextField("Port", text: $link.port)
            Picker("Condition", selection: $condition) {
                ForEach(reachConditions, id: \.self) { Text($0).tag($0) }
            }
            Button(busy ? "Probing…" : "Probe") {
                busy = true
                Task {
                    var lines: [String] = []
                    for host in [link.host, host2] where !host.isEmpty {
                        let r = await ReachProbe.run(host: host, port: link.port, condition: condition)
                        store.results.reach.append(r)
                        lines.append("\(host): \(r.status.map { "HTTP \($0)" } ?? "err \(r.errorCode ?? 0)") \(r.elapsedMs)ms prox=\(r.isProxyConnection.map(String.init) ?? "?") cell=\(r.isCellular.map(String.init) ?? "?") rem=\(r.remoteAddress ?? "?")")
                    }
                    last = lines.joined(separator: "\n")
                    busy = false
                }
            }.disabled(busy)
            if !last.isEmpty { Text(last).font(.footnote) }
        }.navigationTitle("Reach")
    }
}
