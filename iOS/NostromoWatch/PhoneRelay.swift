// Nostromo watchOS — PhoneRelay.swift
//
// The watch's one way out: WatchConnectivity to the paired iPhone. The watch makes no network request of
// its own (no ATS keys, no local-network keys): a request it needs goes to the phone as a `WatchRelay`
// envelope (the allow-list is checked here before sending and again on the phone), and the phone answers
// with the primary's exact status and body. It also receives the phone's `{code, expires_at_ms}` after
// "Add Apple Watch", live (`sendMessage`) or queued (`transferUserInfo`).

import Foundation
import WatchConnectivity
import NostromoKit

final class PhoneRelay: NSObject, WatchRelaying, WCSessionDelegate {

    /// The phone became reachable or not (main queue).
    var onReachability: ((Bool) -> Void)?
    /// The phone sent a pairing code (main queue).
    var onPairing: ((String, UInt64) -> Void)?

    private let session = WCSession.default

    func activate() {
        session.delegate = self
        session.activate()
    }

    // MARK: - WatchRelaying

    var isReachable: Bool { session.activationState == .activated && session.isReachable }

    func send(_ request: WatchRelayRequest) async -> Result<WatchRelayResponse, WatchRelayFailure> {
        guard let message = try? WatchRelay.message(for: request) else { return .failure(.refused) }
        guard isReachable else { return .failure(.phoneUnreachable) }
        return await withCheckedContinuation { continuation in
            session.sendMessage(message, replyHandler: { reply in
                continuation.resume(returning: WatchRelay.outcome(fromReply: reply))
            }, errorHandler: { _ in
                continuation.resume(returning: .failure(.phoneUnreachable))
            })
        }
    }

    func probeServerKey() async -> Result<String, WatchRelayFailure> {
        guard isReachable else { return .failure(.phoneUnreachable) }
        return await withCheckedContinuation { continuation in
            session.sendMessage(WatchLinkMessage.probeRequest(), replyHandler: { reply in
                if let fingerprint = WatchLinkMessage.fingerprint(fromProbeReply: reply) {
                    continuation.resume(returning: .success(fingerprint))
                } else {
                    continuation.resume(returning: .failure(.unreachable))
                }
            }, errorHandler: { _ in
                continuation.resume(returning: .failure(.phoneUnreachable))
            })
        }
    }

    // MARK: - WCSessionDelegate

    func session(_ session: WCSession, activationDidCompleteWith activationState: WCSessionActivationState,
                 error: Error?) {
        reachabilityChanged()
    }

    func sessionReachabilityDidChange(_ session: WCSession) {
        reachabilityChanged()
    }

    func session(_ session: WCSession, didReceiveMessage message: [String: Any]) {
        received(message)
    }

    func session(_ session: WCSession, didReceiveUserInfo userInfo: [String: Any] = [:]) {
        received(userInfo)
    }

    // MARK: - Private

    private func reachabilityChanged() {
        let reachable = isReachable
        DispatchQueue.main.async { self.onReachability?(reachable) }
    }

    private func received(_ message: [String: Any]) {
        guard let payload = WatchLinkMessage.pairPayload(from: message) else { return }
        DispatchQueue.main.async { self.onPairing?(payload.code, payload.expiresAtMs) }
    }
}
