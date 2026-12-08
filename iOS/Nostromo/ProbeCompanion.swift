// THROWAWAY SPIKE — never merged. Phone side of the watch probe.
import SwiftUI
import UIKit
import UserNotifications
import WatchConnectivity

final class ProbeCompanion: NSObject, WCSessionDelegate, ObservableObject {
    static let shared = ProbeCompanion()
    static let resultsKey = "probe.latestResults"

    @Published var latestResults: String = UserDefaults.standard.string(forKey: ProbeCompanion.resultsKey) ?? ""

    func activate() {
        guard WCSession.isSupported() else { return }
        WCSession.default.delegate = self
        WCSession.default.activate()
    }

    func session(_ s: WCSession, activationDidCompleteWith state: WCSessionActivationState, error: Error?) {
        guard state == .activated else { return }
        let host = ConnectionSettings.lastAddress ?? ""
        let port = String(ConnectionSettings.webSocketPort)
        try? s.updateApplicationContext(["host": host, "port": port])
    }

    func sessionDidBecomeInactive(_ s: WCSession) {}
    func sessionDidDeactivate(_ s: WCSession) { s.activate() }

    func session(_ s: WCSession, didReceiveMessage message: [String: Any], replyHandler: @escaping ([String: Any]) -> Void) {
        // Application state at receipt: .background means the phone app was woken for this message.
        let stateAtReceipt = DispatchQueue.main.sync { UIApplication.shared.applicationState }
        let stateName = stateAtReceipt == .active ? "active" : stateAtReceipt == .inactive ? "inactive" : "background"
        guard message["probe"] as? String == "reach",
              let host = message["host"] as? String, let port = message["port"] as? String,
              let url = URL(string: "http://\(host):\(port)/") else {
            replyHandler(["error": "bad message", "appState": stateName]); return
        }
        var req = URLRequest(url: url)
        req.timeoutInterval = 5
        let start = Date()
        URLSession(configuration: .ephemeral).dataTask(with: req) { _, resp, err in
            let ms = Int(Date().timeIntervalSince(start) * 1000)
            var reply: [String: Any] = ["appState": stateName, "elapsedMs": ms]
            if let http = resp as? HTTPURLResponse { reply["status"] = http.statusCode }
            if let err { reply["error"] = "\((err as NSError).domain) \((err as NSError).code)" }
            replyHandler(reply)
        }.resume()
    }

    func session(_ s: WCSession, didReceiveUserInfo userInfo: [String: Any] = [:]) {
        guard let json = userInfo["probeResults"] as? String else { return }
        UserDefaults.standard.set(json, forKey: Self.resultsKey)
        DispatchQueue.main.async { self.latestResults = json }
    }

    // MARK: Fact 4 — notification copy

    func scheduleTestNotification() async {
        let center = UNUserNotificationCenter.current()
        _ = try? await center.requestAuthorization(options: [.alert, .sound, .badge, .timeSensitive])
        // Category with NO actions.
        center.setNotificationCategories([
            UNNotificationCategory(identifier: "nostromo.approval", actions: [], intentIdentifiers: [], options: [])
        ])
        let content = UNMutableNotificationContent()
        content.title = "Approval · probe"
        content.body = "A session is waiting for your approval"
        content.categoryIdentifier = "nostromo.approval"
        content.threadIdentifier = "probe"
        content.interruptionLevel = .timeSensitive
        let trigger = UNTimeIntervalNotificationTrigger(timeInterval: 15, repeats: false)
        try? await center.add(UNNotificationRequest(identifier: UUID().uuidString, content: content, trigger: trigger))
    }
}
