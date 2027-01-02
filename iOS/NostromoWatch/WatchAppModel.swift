// Nostromo watchOS — WatchAppModel.swift
//
// The watch app's one model: Kit's `WatchSession` over `PhoneRelay` (the pairing, and while paired the
// snapshot read through the phone and the list made from it), whether the phone is reachable now (never
// a stale "connected"), what a mirrored notification action asked for, and which host a tapped
// notification named.
//
// The complication: reloaded only when what it shows would change, and refreshed in the background about
// every 15 minutes through the phone, and when the phone wakes the app because something changed. With no
// reply nothing is written and nothing reloaded.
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

    @Published private(set) var phoneReachable = false
    @Published var openOnPhone: OpenOnPhone?
    /// The host of a tapped notification, until the list has scrolled to it.
    @Published var scrollHost: String?

    var pairing: WatchPairingModel { session.pairing }
    /// Only while paired.
    @Published private(set) var transport: WatchRelayTransport?
    @Published private(set) var list: WatchListModel?

    private let relay: PhoneRelay
    private let session: WatchSession

    override init() {
        let relay = PhoneRelay()
        self.relay = relay
        let store = KeychainWatchCredentialStore(passcodeSet: {
            LAContext().canEvaluatePolicy(.deviceOwnerAuthentication, error: nil)
        })
        // Where the list keeps `summary.json` for the complication: the app group.
        let sharedDirectory = FileManager.default.containerURL(
            forSecurityApplicationGroupIdentifier: WidgetSummary.watchAppGroup)
        let complication = ComplicationReloader(directory: sharedDirectory) {
            WidgetCenter.shared.reloadTimelines(ofKind: ComplicationState.widgetKind)
        }
        self.session = WatchSession(relay: relay, store: store, directory: sharedDirectory,
                                    complication: complication, relayActivated: { relay.isActivated })
        super.init()
        session.$transport.assign(to: &$transport)
        session.$list.assign(to: &$list)
        relay.onReachability = { [weak self] reachable in
            self?.phoneReachable = reachable
            self?.session.reachabilityChanged()
        }
        relay.onContext = { [weak self] context in self?.transport?.receivedApplicationContext(context) }
        relay.onPairing = { [weak self] code, expiresAtMs in
            guard let self else { return }
            Task { await self.pairing.receivedPhonePairing(code: code, expiresAtMs: expiresAtMs) }
        }
        relay.onWake = { [weak self] in _ = self?.session.woken() }
        relay.activate()
        UNUserNotificationCenter.current().delegate = self
    }

    /// The app came to the front.
    func becameActive() {
        session.becameActive()
    }

    /// Asks the system to wake the app again.
    func scheduleBackgroundRefresh() {
        WKApplication.shared().scheduleBackgroundRefresh(
            withPreferredDate: Date().addingTimeInterval(Self.refreshInterval),
            userInfo: Self.refreshIdentifier as NSString) { _ in }
    }

    /// One background wake.
    func backgroundRefresh() async {
        scheduleBackgroundRefresh()
        await session.backgroundRefresh()
    }

    /// The connectivity background task. It schedules nothing: the 15-minute refresh is its own chain.
    func connectivityWake() async {
        await session.connectivityWake()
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
