// What "Arm" leaves behind: the keys, the evaluated context, and when and in which launch it happened.

import Foundation
import LocalAuthentication

@MainActor
final class ProbeState: ObservableObject {
    static let shared = ProbeState()
    /// New every time the process starts.
    static let launchID = UUID().uuidString

    private static let armedAtKey = "armedAt"
    private static let armLaunchKey = "armLaunch"

    /// The context that passed Face ID at Arm. Kept in the background too; gone when the process ends.
    private(set) var heldContext: LAContext?
    @Published private(set) var status = "Not armed in this launch."

    var armedAt: Date? { UserDefaults.standard.object(forKey: Self.armedAtKey) as? Date }
    var armLaunch: String? { UserDefaults.standard.string(forKey: Self.armLaunchKey) }

    func arm() async {
        let run = ProbeRun.begin("arm")
        disarm()
        let context = LAContext()
        context.touchIDAuthenticationAllowableReuseDuration = 0
        do {
            _ = try await context.evaluatePolicy(.deviceOwnerAuthenticationWithBiometrics,
                                                 localizedReason: "Make the three test keys")
            try ProbeKeys.makeAll(context: context)
            // From here on the held context can be used but can never prompt.
            context.interactionNotAllowed = true
            heldContext = context
            UserDefaults.standard.set(Date(), forKey: Self.armedAtKey)
            UserDefaults.standard.set(Self.launchID, forKey: Self.armLaunchKey)
            status = "Armed."
            run.end("armed, three keys made")
        } catch {
            context.invalidate()
            status = "Arm failed: \(describeError(error))"
            run.end("failed: \(describeError(error))")
        }
    }

    func deleteKeys() {
        let run = ProbeRun.begin("delete keys")
        disarm()
        do {
            try ProbeKeys.deleteAll()
            status = "Test keys deleted."
            run.end("deleted")
        } catch {
            status = "Delete failed: \(describeError(error))"
            run.end("failed: \(describeError(error))")
        }
    }

    private func disarm() {
        heldContext?.invalidate()
        heldContext = nil
        UserDefaults.standard.removeObject(forKey: Self.armedAtKey)
        UserDefaults.standard.removeObject(forKey: Self.armLaunchKey)
        status = "Not armed in this launch."
    }
}
