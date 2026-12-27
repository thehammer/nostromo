// Nostromo watchOS — WatchAppModel.swift
//
// The watch app's one model: the pairing (Kit's `WatchPairingModel`, over `PhoneRelay`), whether the phone
// is reachable now (never a stale "connected"), and what a mirrored notification action asked for.
//
// Mirrored actions: once this app is installed, "Answer…" or "Deny" tapped on a phone notification shown
// on the watch can be delivered HERE. The watch answers nothing: it shows "Open on iPhone" with the host
// and sends nothing (`WatchNotificationResponder`).

import Foundation
import LocalAuthentication
import UserNotifications
import NostromoKit

@MainActor
final class WatchAppModel: NSObject, ObservableObject {

    /// "Open on iPhone", for the host a mirrored action named.
    struct OpenOnPhone: Identifiable, Equatable {
        let id = UUID()
        let host: String?
    }

    let pairing: WatchPairingModel
    @Published private(set) var phoneReachable = false
    @Published var openOnPhone: OpenOnPhone?

    private let relay: PhoneRelay

    override init() {
        let relay = PhoneRelay()
        self.relay = relay
        let store = KeychainWatchCredentialStore(passcodeSet: {
            LAContext().canEvaluatePolicy(.deviceOwnerAuthentication, error: nil)
        })
        self.pairing = WatchPairingModel(relay: relay, store: store)
        super.init()
        relay.onReachability = { [weak self] reachable in self?.phoneReachable = reachable }
        relay.onPairing = { [weak self] code, expiresAtMs in
            guard let self else { return }
            Task { await self.pairing.receivedPhonePairing(code: code, expiresAtMs: expiresAtMs) }
        }
        relay.activate()
        UNUserNotificationCenter.current().delegate = self
    }
}

extension WatchAppModel: UNUserNotificationCenterDelegate {
    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter,
                                            didReceive response: UNNotificationResponse,
                                            withCompletionHandler completionHandler: @escaping () -> Void) {
        let outcome = WatchNotificationResponder.outcome(
            actionIdentifier: response.actionIdentifier,
            userInfo: response.notification.request.content.userInfo)
        Task { @MainActor in
            if case .openOnIPhone(let host) = outcome { self.openOnPhone = OpenOnPhone(host: host) }
            completionHandler()
        }
    }
}
