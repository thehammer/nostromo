// THROWAWAY SPIKE — never merged. Fact 2: can the app tell Wrist Detection is off?
import SwiftUI
import LocalAuthentication
import WatchKit

let wristConditions = ["on-wrist-unlocked-wd-on", "off-wrist-unlocked-by-passcode-wd-on",
                       "on-wrist-wd-off", "after-reboot-not-unlocked"]

enum WristProbe {
    static func run(condition: String) async -> WristRun {
        let ctx = LAContext()
        var err: NSError?
        let canWD = ctx.canEvaluatePolicy(.deviceOwnerAuthenticationWithWristDetection, error: &err)
        let wdErr = err
        var err2: NSError?
        let canOwner = LAContext().canEvaluatePolicy(.deviceOwnerAuthentication, error: &err2)
        var run = WristRun(condition: condition, canWristDetection: canWD,
                           wristDetectionErrorCode: wdErr?.code, wristDetectionErrorDomain: wdErr?.domain,
                           canDeviceOwnerAuth: canOwner, deviceOwnerAuthErrorCode: err2?.code,
                           promptSuspected: false,
                           wristLocation: WKInterfaceDevice.current().wristLocation == .left ? "left" : "right")
        // evaluatePolicy must not prompt; a long elapsed time suggests a prompt appeared.
        let start = Date()
        let evalCtx = LAContext()
        do {
            let ok = try await evalCtx.evaluatePolicy(.deviceOwnerAuthenticationWithWristDetection,
                                                      localizedReason: "Probe")
            run.evaluateOK = ok
        } catch {
            run.evaluateOK = false
            run.evaluateErrorCode = (error as NSError).code
            run.evaluateErrorDomain = (error as NSError).domain
        }
        let ms = Int(Date().timeIntervalSince(start) * 1000)
        run.evaluateElapsedMs = ms
        run.promptSuspected = ms > 1500
        return run
    }
}

struct WristProbeView: View {
    @ObservedObject var store = ProbeStore.shared
    @State private var condition = wristConditions[0]
    @State private var busy = false
    @State private var last = ""

    var body: some View {
        List {
            Picker("Condition", selection: $condition) {
                ForEach(wristConditions, id: \.self) { Text($0).tag($0) }
            }
            Button(busy ? "Checking…" : "Check") {
                busy = true
                Task {
                    let r = await WristProbe.run(condition: condition)
                    store.results.wrist.append(r)
                    last = "canWD=\(r.canWristDetection) code=\(r.wristDetectionErrorCode.map(String.init) ?? "-")\ncanOwner=\(r.canDeviceOwnerAuth)\neval=\(r.evaluateOK.map(String.init) ?? "-") code=\(r.evaluateErrorCode.map(String.init) ?? "-") \(r.evaluateElapsedMs ?? 0)ms\nprompt?=\(r.promptSuspected)"
                    busy = false
                }
            }.disabled(busy)
            if !last.isEmpty { Text(last).font(.footnote) }
        }.navigationTitle("Wrist")
    }
}
