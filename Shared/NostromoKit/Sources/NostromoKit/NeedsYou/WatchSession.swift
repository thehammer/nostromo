// NostromoKit — WatchSession.swift
//
// The watch app's life across wakes: the pairing, and while paired the transport and the list made from
// it. The app hands it what wakes it (activation, reachability, background refresh, the iPhone's wake
// and the connectivity background task that delivers it).
//
// The credential can't be read while the watch is locked. While that lasts (`.unknown`) nothing here
// writes, deletes, reloads or sends; every wake reads again. Only a watch that is definitely not paired
// (or was removed) has its files removed and its complication redrawn.

import Foundation
import Combine

@MainActor
public final class WatchSession: ObservableObject {

    public let pairing: WatchPairingModel
    /// Only while paired.
    @Published public private(set) var transport: WatchRelayTransport?
    @Published public private(set) var list: WatchListModel?

    private let relay: any WatchRelaying
    private let directory: URL?
    private let complication: ComplicationReloader
    private let relayActivated: () -> Bool
    private let contentWait: Duration
    /// The fetch an iPhone's wake started, while it runs.
    private var wake: Task<Void, Never>?
    private var pairingWatch: AnyCancellable?
    private var removalWatch: AnyCancellable?

    /// `directory` holds the list's files (the app passes its app group). `relayActivated`: whether
    /// WatchConnectivity can send yet. `contentWait`: the longest `connectivityWake()` waits for a delivery.
    public init(relay: any WatchRelaying, store: any WatchCredentialStoring, directory: URL?,
                complication: ComplicationReloader, relayActivated: @escaping () -> Bool,
                contentWait: Duration = .seconds(5)) {
        self.relay = relay
        self.directory = directory
        self.complication = complication
        self.relayActivated = relayActivated
        self.contentWait = contentWait
        pairing = WatchPairingModel(relay: relay, store: store)
        pairingWatch = pairing.$state.sink { [weak self] state in
            MainActor.assumeIsolated { self?.pairingChanged(state) }
        }
    }

    /// The app came to the front.
    public func becameActive() {
        pairing.reread()
        // Before activation nothing can be sent; activation itself triggers the first request.
        guard relayActivated() else { return }
        transport?.refreshNow()
    }

    /// WatchConnectivity activated, or the iPhone came or went.
    public func reachabilityChanged() {
        pairing.reread()
        // Not paired: a request queued by an earlier run must not deliver its token.
        if transport == nil, pairing.state != .unknown, relayActivated() { relay.cancelQueued() }
        // Reachable: fetch. Not: say so, keep the last list, and leave a request for the phone.
        transport?.refreshNow()
    }

    /// One background wake: a snapshot through the phone. The list writes the summary when one arrives.
    public func backgroundRefresh() async {
        pairing.reread()
        guard pairing.state != .unknown else { return }
        // A background launch gets here before WatchConnectivity has activated.
        for _ in 0..<60 where !relayActivated() {
            try? await Task.sleep(for: .milliseconds(50))
        }
        await transport?.refreshToCompletion()
    }

    /// The iPhone's wake: the same fetch as a background refresh. Wakes that arrive while one runs join it.
    @discardableResult
    public func woken() -> Task<Void, Never> {
        if let wake { return wake }
        let task: Task<Void, Never> = Task { [weak self] in
            await self?.backgroundRefresh()
            self?.wake = nil
        }
        wake = task
        return task
    }

    /// The connectivity background task. It is not over until what WatchConnectivity had to deliver is
    /// applied (so `summary.json` is written) and any fetch is done; it waits at most `contentWait` for
    /// the delivery, and starts no fetch of its own.
    public func connectivityWake() async {
        pairing.reread()
        guard pairing.state != .unknown else { return }
        let clock = ContinuousClock()
        let deadline = clock.now.advanced(by: contentWait)
        // A cancelled sleep returns at once, so cancellation has to end the loop.
        while !Task.isCancelled, !relayActivated() || relay.hasContentPending, clock.now < deadline {
            try? await Task.sleep(for: .milliseconds(50))
        }
        // The delegate hands deliveries to the main queue: let that run before looking at what it started.
        try? await Task.sleep(for: .milliseconds(50))
        await wake?.value
        await transport?.settled()
    }

    private func pairingChanged(_ state: WatchPairingModel.State) {
        if state == .unknown { return }
        guard case .paired = state, let credential = pairing.credential else {
            removalWatch = nil
            transport?.stop()
            transport = nil
            list = nil
            // Nothing of a watch that is not paired stays on its face, even from an earlier run.
            WatchListModel.removeFiles(in: directory)
            complication.update()
            return
        }
        guard transport == nil else { return }
        let transport = WatchRelayTransport(relay: relay, token: credential.token)
        removalWatch = transport.$status.sink { [weak self] status in
            MainActor.assumeIsolated {
                if status == .removed { self?.pairing.removed() }
            }
        }
        list = WatchListModel(transport: transport, primaryName: credential.primaryName, directory: directory,
                              onSummaryWritten: { [complication] in
                                  MainActor.assumeIsolated { complication.update() }
                              })
        self.transport = transport
        if relayActivated() { transport.start() }
    }
}
