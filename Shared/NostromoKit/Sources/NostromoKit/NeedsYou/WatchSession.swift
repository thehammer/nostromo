// NostromoKit — WatchSession.swift
//
// The watch app's life across wakes: the pairing, and while paired the transport and the list made from
// it. The app hands it what wakes it (activation, reachability, background refresh).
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
    private var pairingWatch: AnyCancellable?
    private var removalWatch: AnyCancellable?

    /// `directory` holds the list's files (the app passes its app group). `relayActivated`: whether
    /// WatchConnectivity can send yet.
    public init(relay: any WatchRelaying, store: any WatchCredentialStoring, directory: URL?,
                complication: ComplicationReloader, relayActivated: @escaping () -> Bool) {
        self.relay = relay
        self.directory = directory
        self.complication = complication
        self.relayActivated = relayActivated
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
