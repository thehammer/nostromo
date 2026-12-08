// THROWAWAY SPIKE — never merged. Fact 3: can the Secure Enclave itself enforce presence?
import SwiftUI
import CryptoKit
import LocalAuthentication
import WatchKit

@MainActor
final class KeyModel: ObservableObject {
    @Published var status = ""
    @Published var askedForPasscode = false
    private var keyA: SecureEnclave.P256.Signing.PrivateKey?
    private var keyB: SecureEnclave.P256.Signing.PrivateKey?
    private var session: WKExtendedRuntimeSession?
    private var sessionDelegate: SessionDelegate?

    func make(_ which: String) {
        var flags: SecAccessControlCreateFlags = [.privateKeyUsage]
        if which == "B" { flags.insert(.userPresence) }
        do {
            let ac = SecAccessControlCreateWithFlags(nil, kSecAttrAccessibleWhenPasscodeSetThisDeviceOnly, flags, nil)!
            let key = try SecureEnclave.P256.Signing.PrivateKey(accessControl: ac)
            if which == "A" { keyA = key } else { keyB = key }
            record("make \(which)", ok: true, error: nil, ms: 0)
        } catch {
            record("make \(which)", ok: false, error: "\(error)", ms: 0)
        }
    }

    func sign(_ which: String, context: LAContext? = nil, label: String? = nil) async {
        let action = label ?? "sign \(which)"
        guard let key = which == "A" ? keyA : keyB else {
            record(action, ok: false, error: "key not made", ms: 0); return
        }
        let start = Date()
        do {
            var useKey = key
            if let context {
                useKey = try SecureEnclave.P256.Signing.PrivateKey(dataRepresentation: key.dataRepresentation,
                                                                    authenticationContext: context)
            }
            let msg = Data((0..<32).map { _ in UInt8.random(in: 0...255) })
            _ = try useKey.signature(for: msg)
            record(action, ok: true, error: nil, ms: Int(Date().timeIntervalSince(start) * 1000))
        } catch {
            record(action, ok: false, error: "\(error)", ms: Int(Date().timeIntervalSince(start) * 1000))
        }
    }

    func signBWithWristContext() async {
        let ctx = LAContext()
        do {
            _ = try await ctx.evaluatePolicy(.deviceOwnerAuthenticationWithWristDetection, localizedReason: "Probe")
        } catch {
            record("wd context evaluate", ok: false, error: "\(error)", ms: 0)
        }
        await sign("B", context: ctx, label: "sign B with wd context")
    }

    func signBothIn15s() {
        let s = WKExtendedRuntimeSession()
        let d = SessionDelegate()
        s.delegate = d
        sessionDelegate = d
        session = s
        s.start()
        if s.state == .invalid {
            record("extended runtime start", ok: false, error: "session invalid after start()", ms: 0)
        }
        status = "signing in 15 s — take the watch off now"
        Task {
            try? await Task.sleep(nanoseconds: 15_000_000_000)
            await sign("A", label: "sign A after 15s")
            await sign("B", label: "sign B after 15s")
            session?.invalidate()
        }
    }

    func record(_ action: String, ok: Bool, error: String?, ms: Int) {
        let asked = askedForPasscode
        ProbeStore.shared.results.keys.append(KeyRun(action: action, ok: ok, error: error, elapsedMs: ms,
                                                     askedForPasscode: action.hasPrefix("make") ? nil : asked))
        status = "\(action): \(ok ? "OK" : "FAIL") \(ms)ms \(error ?? "")"
        askedForPasscode = false
    }
}

final class SessionDelegate: NSObject, WKExtendedRuntimeSessionDelegate {
    func extendedRuntimeSessionDidStart(_ s: WKExtendedRuntimeSession) {}
    func extendedRuntimeSessionWillExpire(_ s: WKExtendedRuntimeSession) {}
    func extendedRuntimeSession(_ s: WKExtendedRuntimeSession, didInvalidateWith reason: WKExtendedRuntimeSessionInvalidationReason, error: Error?) {
        DispatchQueue.main.async {
            ProbeStore.shared.results.notes.append("extended runtime invalidated: reason=\(reason.rawValue) \(error.map { "\($0)" } ?? "")")
        }
    }
}

struct KeyProbeView: View {
    @StateObject private var model = KeyModel()

    var body: some View {
        List {
            Toggle("I was asked for the passcode", isOn: $model.askedForPasscode)
            Button("Make key A (no presence)") { model.make("A") }
            Button("Make key B (userPresence)") { model.make("B") }
            Button("Sign with A") { Task { await model.sign("A") } }
            Button("Sign with B") { Task { await model.sign("B") } }
            Button("Sign B with wrist-detection context") { Task { await model.signBWithWristContext() } }
            Button("Sign A and B in 15 s") { model.signBothIn15s() }
            if !model.status.isEmpty { Text(model.status).font(.footnote) }
        }.navigationTitle("Keys")
    }
}
