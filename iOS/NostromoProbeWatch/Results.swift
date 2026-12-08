// THROWAWAY SPIKE — never merged. Results model shared by all probes.
import Foundation
import WatchConnectivity

struct ReachRun: Codable, Identifiable {
    var id = UUID()
    var at = Date()
    var condition: String
    var url: String
    var status: Int?
    var errorCode: Int?
    var errorDomain: String?
    var elapsedMs: Int
    var isProxyConnection: Bool?
    var isCellular: Bool?
    var isConstrained: Bool?
    var isExpensive: Bool?
    var remoteAddress: String?
    var localAddress: String?
    var networkProtocolName: String?
}

struct RelayRun: Codable, Identifiable {
    var id = UUID()
    var at = Date()
    var isReachableBefore: Bool
    var roundTripMs: Int
    var reply: [String: String]
    var error: String?
}

struct WristRun: Codable, Identifiable {
    var id = UUID()
    var at = Date()
    var condition: String
    var canWristDetection: Bool
    var wristDetectionErrorCode: Int?
    var wristDetectionErrorDomain: String?
    var canDeviceOwnerAuth: Bool
    var deviceOwnerAuthErrorCode: Int?
    var evaluateOK: Bool?
    var evaluateErrorCode: Int?
    var evaluateErrorDomain: String?
    var evaluateElapsedMs: Int?
    var promptSuspected: Bool
    var wristLocation: String
}

struct KeyRun: Codable, Identifiable {
    var id = UUID()
    var at = Date()
    var action: String
    var ok: Bool
    var error: String?
    var elapsedMs: Int
    var askedForPasscode: Bool?
}

struct DeviceInfo: Codable {
    var watchOS = ""
    var model = ""
    var screenWidthPt = 0.0
    var screenHeightPt = 0.0
    var wristLocation = ""
    var handGestureShortcutSupported = false
}

struct ProbeResults: Codable {
    var device = DeviceInfo()
    var reach: [ReachRun] = []
    var relay: [RelayRun] = []
    var wrist: [WristRun] = []
    var keys: [KeyRun] = []
    var notes: [String] = []
}

@MainActor
final class ProbeStore: ObservableObject {
    static let shared = ProbeStore()
    @Published var results = ProbeResults()
    @Published var sendStatus = ""

    func send() {
        let enc = JSONEncoder()
        enc.dateEncodingStrategy = .iso8601 // UTC timestamps
        enc.outputFormatting = [.prettyPrinted, .sortedKeys]
        guard let data = try? enc.encode(results), let json = String(data: data, encoding: .utf8) else {
            sendStatus = "encode failed"; return
        }
        guard WCSession.isSupported() else { sendStatus = "no WCSession"; return }
        WCSession.default.transferUserInfo(["probeResults": json])
        sendStatus = "queued \(json.count) chars at \(Date().formatted(date: .omitted, time: .standard))"
    }
}
