#if !os(tvOS)
// Only an iPhone or iPad looks at Changes: not the Apple TV (read-only) and not the watch.
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
#if !os(watchOS)
// NostromoKit — ChangesDemand.swift
//
// When the phone tells the Macs it is looking at Changes (`changes_watch`). It is a lease: said when the
// tab comes on screen in an active app over a connected Mac that knows it, renewed every minute, and
// given back when he leaves. The daemon lapses it after 90 s and with the connection.

import Foundation

@MainActor
public final class ChangesDemand {

    public static let renewEvery: TimeInterval = 60

    public private(set) var isLooking = false
    private var tabShown = false
    private var appActive = false
    private var connected = false
    private var supported = false
    private var cancelRenewal: (() -> Void)?

    private let schedule: SessionListRefresher.Schedule
    private let send: (_ visible: Bool, _ refresh: Bool) -> Void
    private let onLook: () -> Void

    /// `onLook` runs when a check may follow: a lease beginning, or a refresh. Not on a renewal.
    public init(schedule: @escaping SessionListRefresher.Schedule,
                send: @escaping (_ visible: Bool, _ refresh: Bool) -> Void,
                onLook: @escaping () -> Void = {}) {
        self.schedule = schedule
        self.send = send
        self.onLook = onLook
    }

    public func setTabShown(_ shown: Bool) {
        tabShown = shown
        update()
    }

    public func setAppActive(_ active: Bool) {
        appActive = active
        update()
    }

    public func setLink(connected: Bool, supported: Bool) {
        self.connected = connected
        self.supported = supported
        update()
    }

    /// Pull to refresh: ask for a check now.
    public func refresh() {
        guard isLooking else { return }
        onLook()
        send(true, true)
    }

    /// Unpaired: stop, and say nothing.
    public func reset() {
        stopRenewing()
        isLooking = false
        tabShown = false
    }

    private func update() {
        let wanted = tabShown && appActive && connected && supported
        guard wanted != isLooking else { return }
        isLooking = wanted
        if wanted {
            onLook()
            send(true, false)
            cancelRenewal = schedule(Self.renewEvery, true) { [weak self] in
                MainActor.assumeIsolated { self?.renew() }
            }
        } else {
            stopRenewing()
            // A lost connection took the lease with it.
            if connected && supported { send(false, false) }
        }
    }

    private func renew() {
        if isLooking { send(true, false) }
    }

    private func stopRenewing() {
        cancelRenewal?()
        cancelRenewal = nil
    }
}
#endif
#endif
