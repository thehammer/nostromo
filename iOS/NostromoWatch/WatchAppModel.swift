// Nostromo watchOS — WatchAppModel.swift
//
// The watch app's one model: the pairing (Kit's `WatchPairingModel`, over `PhoneRelay`), the snapshot
// read through the phone while paired (Kit's `WatchRelayTransport`) and the list made from it (Kit's
// `WatchListModel`), whether the phone is reachable now (never a stale "connected"), what a mirrored
// notification action asked for, and which host a tapped notification named.
//
// Mirrored actions: once this app is installed, "Answer…" or "Deny" tapped on a phone notification shown
// on the watch can be delivered HERE. The watch answers nothing: it shows "Open on iPhone" with the host
// and sends nothing (`WatchNotificationResponder`).

import Foundation
import Combine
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
    /// The host of a tapped notification, until the list has scrolled to it.
    @Published var scrollHost: String?
    /// Only while paired.
    @Published private(set) var transport: WatchRelayTransport?
    @Published private(set) var list: WatchListModel?

    /// Where the list keeps `summary.json` for the complication: the app group.
    private let sharedDirectory = FileManager.default.containerURL(
        forSecurityApplicationGroupIdentifier: "group.com.hammer.nostromo.ios.watch")

    private let relay: PhoneRelay
    private let store: any WatchCredentialStoring
    private var pairingWatch: AnyCancellable?
    private var removalWatch: AnyCancellable?

    override init() {
        let relay = PhoneRelay()
        self.relay = relay
        let store = KeychainWatchCredentialStore(passcodeSet: {
            LAContext().canEvaluatePolicy(.deviceOwnerAuthentication, error: nil)
        })
        self.store = store
        self.pairing = WatchPairingModel(relay: relay, store: store)
        super.init()
        relay.onReachability = { [weak self] reachable in
            self?.phoneReachable = reachable
            // Not paired: a request queued by an earlier run must not deliver its token.
            if let self, self.transport == nil, self.relay.isActivated { self.relay.cancelQueued() }
            // Reachable: fetch. Not: say so, keep the last list, and leave a request for the phone.
            self?.transport?.refreshNow()
        }
        relay.onContext = { [weak self] context in self?.transport?.receivedApplicationContext(context) }
        relay.onPairing = { [weak self] code, expiresAtMs in
            guard let self else { return }
            Task { await self.pairing.receivedPhonePairing(code: code, expiresAtMs: expiresAtMs) }
        }
        pairingWatch = pairing.$state.sink { [weak self] state in self?.pairingChanged(state) }
        relay.activate()
        UNUserNotificationCenter.current().delegate = self
    }

    /// The app came to the front.
    func becameActive() {
        // Before activation nothing can be sent; activation itself triggers the first request.
        guard relay.isActivated else { return }
        transport?.refreshNow()
    }

    private func pairingChanged(_ state: WatchPairingModel.State) {
        guard case .paired = state, let credential = store.load() else {
            removalWatch = nil
            transport?.stop()
            transport = nil
            list = nil
            // Nothing of a watch that is not paired stays on its face, even from an earlier run.
            WatchListModel.removeFiles(in: sharedDirectory)
            return
        }
        guard transport == nil else { return }
        let transport = WatchRelayTransport(relay: relay, token: credential.token)
        removalWatch = transport.$status.sink { [weak self] status in
            if status == .removed { self?.pairing.removed() }
        }
        list = WatchListModel(transport: transport, primaryName: credential.primaryName, directory: sharedDirectory)
        self.transport = transport
        if relay.isActivated { transport.start() }
    }
}

extension WatchAppModel: UNUserNotificationCenterDelegate {
    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter,
                                            didReceive response: UNNotificationResponse,
                                            withCompletionHandler completionHandler: @escaping () -> Void) {
        let outcome = WatchNotificationResponder.outcome(
            actionIdentifier: response.actionIdentifier,
            userInfo: response.notification.request.content.userInfo)
        let tappedHost = response.notification.request.content.userInfo["host"] as? String
        Task { @MainActor in
            if case .openOnIPhone(let host) = outcome { self.openOnPhone = OpenOnPhone(host: host) }
            if case .openApp = outcome { self.scrollHost = tappedHost }
            completionHandler()
        }
    }
}
