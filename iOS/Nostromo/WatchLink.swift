// Nostromo iOS — WatchLink.swift
//
// The iPhone's side of WatchConnectivity for the Apple Watch app (`docs/device-watch.md`). The watch makes
// no network request of its own; this phone is its pipe for exactly what `WatchRelay` allows:
//
//   * "Add Apple Watch": the code the primary minted goes to the watch as `{code, expires_at_ms}`
//     (`sendMessage` when the watch is reachable, else `transferUserInfo`, cancelled at expiry);
//   * the watch's relay envelope: checked against the Kit allow-list, sent to the primary with THIS
//     phone's pinned session, and the exact status and body handed back (`WatchRelay.forward`);
//   * the watch's server-key probe (typed-code fallback): the primary's key fingerprint, read here.
//
// It never signs for the watch, never lends this phone's credential, and keeps nothing: the watch's
// credential passes through the reply and is forgotten. Nothing here logs.

import Foundation
import Combine
import WatchConnectivity
import NostromoKit

final class WatchLink: NSObject, ObservableObject, WatchCompanionLink, WCSessionDelegate {

    /// Where this phone reaches the primary, and the pin it trusts there (nil: not paired over TLS).
    struct Primary {
        let server: TvServer
        let pin: ServerPin?
    }

    private let primary: @MainActor () -> Primary?
    private let session: WCSession?
    /// The pairing code on its way by `transferUserInfo`, cancelled at its expiry.
    private var pendingTransfer: WCSessionUserInfoTransfer?

    init(primary: @escaping @MainActor () -> Primary?) {
        self.primary = primary
        self.session = WCSession.isSupported() ? WCSession.default : nil
        super.init()
        session?.delegate = self
        session?.activate()
    }

    // MARK: - WatchCompanionLink

    var isWatchPaired: Bool { session.map { $0.activationState == .activated && $0.isPaired } ?? false }
    var isWatchAppInstalled: Bool { session.map { $0.activationState == .activated && $0.isWatchAppInstalled } ?? false }

    func sendPairing(code: String, expiresAtMs: UInt64) {
        guard let session, session.activationState == .activated else { return }
        let message = WatchLinkMessage.pair(code: code, expiresAtMs: expiresAtMs)
        pendingTransfer?.cancel()
        pendingTransfer = nil
        if session.isReachable {
            session.sendMessage(message, replyHandler: nil) { [weak self] _ in
                // Not delivered after all: queue it, still dropped at expiry.
                DispatchQueue.main.async { self?.queue(message, expiresAtMs: expiresAtMs) }
            }
        } else {
            queue(message, expiresAtMs: expiresAtMs)
        }
    }

    private func queue(_ message: [String: Any], expiresAtMs: UInt64) {
        guard let session else { return }
        let transfer = session.transferUserInfo(message)
        pendingTransfer = transfer
        let nowMs = UInt64(max(0, Date().timeIntervalSince1970 * 1000))
        let remaining = expiresAtMs > nowMs ? Double(expiresAtMs - nowMs) / 1000 : 0
        DispatchQueue.main.asyncAfter(deadline: .now() + remaining) { [weak self] in
            if transfer.isTransferring { transfer.cancel() }
            if self?.pendingTransfer === transfer { self?.pendingTransfer = nil }
        }
    }

    // MARK: - From the watch

    func session(_ session: WCSession, didReceiveMessage message: [String: Any],
                 replyHandler: @escaping ([String: Any]) -> Void) {
        Task { @MainActor [primary] in
            guard let target = primary() else {
                replyHandler(WatchLinkMessage.isProbeRequest(message)
                             ? WatchLinkMessage.probeReply(fingerprint: nil)
                             : WatchRelay.reply(failure: .notPaired))
                return
            }
            if WatchLinkMessage.isProbeRequest(message) {
                let probed = await ServerKeyProbe().probe(host: target.server.host, port: target.server.port)
                replyHandler(WatchLinkMessage.probeReply(fingerprint: try? probed.get().fingerprint))
                return
            }
            replyHandler(await WatchRelay.forward(message: message, server: target.server, pin: target.pin,
                                                  transport: TvURLSessionTransport()))
        }
    }

    // MARK: - WCSessionDelegate

    func session(_ session: WCSession, activationDidCompleteWith activationState: WCSessionActivationState,
                 error: Error?) {
        DispatchQueue.main.async { self.objectWillChange.send() }
    }

    func sessionWatchStateDidChange(_ session: WCSession) {
        DispatchQueue.main.async { self.objectWillChange.send() }
    }

    func sessionDidBecomeInactive(_ session: WCSession) {}

    func sessionDidDeactivate(_ session: WCSession) {
        // The user switched watches: activate again for the new one.
        session.activate()
    }
}
