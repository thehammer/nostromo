// Nostromo watchOS — WatchAppModel.swift
//
// The watch app's one model: the pairing (Kit's `WatchPairingModel`, over `PhoneRelay`), the snapshot
// read through the phone while paired (Kit's `WatchRelayTransport`) and the list made from it (Kit's
// `WatchListModel`), whether the phone is reachable now (never a stale "connected"), what a mirrored
// notification action asked for, and which host a tapped notification named.
//
// The complication: reloaded only when what it shows would change, and refreshed in the background about
// every 15 minutes through the phone. With no reply nothing is written and nothing reloaded.
//
// Mirrored actions: once this app is installed, "Answer…" or "Deny" tapped on a phone notification shown
// on the watch can be delivered HERE. The watch answers nothing: it shows "Open on iPhone" with the host
// and sends nothing (`WatchNotificationResponder`).

import Foundation
import Combine
import LocalAuthentication
import UserNotifications
import WatchKit
import WidgetKit
import NostromoKit

@MainActor
final class WatchAppModel: NSObject, ObservableObject {

    /// One per process: a background launch has no scene to own it.
    static let shared = WatchAppModel()

    static let refreshIdentifier = "needs-you-refresh"
    private static let refreshInterval: TimeInterval = 15 * 60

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
        forSecurityApplicationGroupIdentifier: WidgetSummary.watchAppGroup)
    private let complication: ComplicationReloader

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
        self.complication = ComplicationReloader(directory: sharedDirectory) {
            WidgetCenter.shared.reloadTimelines(ofKind: ComplicationState.widgetKind)
        }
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

    /// Asks the system to wake the app again.
    func scheduleBackgroundRefresh() {
        WKApplication.shared().scheduleBackgroundRefresh(
            withPreferredDate: Date().addingTimeInterval(Self.refreshInterval),
            userInfo: Self.refreshIdentifier as NSString) { _ in }
    }

    /// One background wake: a snapshot through the phone. The list writes the summary when one arrives.
    func backgroundRefresh() async {
        scheduleBackgroundRefresh()
        // A background launch gets here before WatchConnectivity has activated.
        for _ in 0..<60 where !relay.isActivated {
            try? await Task.sleep(for: .milliseconds(50))
        }
        await transport?.refreshToCompletion()
    }

    private func pairingChanged(_ state: WatchPairingModel.State) {
        guard case .paired = state, let credential = store.load() else {
            removalWatch = nil
            transport?.stop()
            transport = nil
            list = nil
            // Nothing of a watch that is not paired stays on its face, even from an earlier run.
            WatchListModel.removeFiles(in: sharedDirectory)
            complication.update()
            return
        }
        guard transport == nil else { return }
        let transport = WatchRelayTransport(relay: relay, token: credential.token)
        removalWatch = transport.$status.sink { [weak self] status in
            if status == .removed { self?.pairing.removed() }
        }
        list = WatchListModel(transport: transport, primaryName: credential.primaryName, directory: sharedDirectory,
                              onSummaryWritten: { [complication] in
                                  MainActor.assumeIsolated { complication.update() }
                              })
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
