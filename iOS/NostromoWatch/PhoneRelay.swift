// Nostromo watchOS — PhoneRelay.swift
//
// The watch's one way out: WatchConnectivity to the paired iPhone. The watch makes no network request of
// its own (no ATS keys, no local-network keys): a request it needs goes to the phone as a `WatchRelay`
// envelope (the allow-list is checked here before sending and again on the phone), and the phone answers
// with the primary's exact status and body. While the phone is away a request can be queued for it
// (`transferUserInfo`, no reply). It also receives the phone's `{code, expires_at_ms}` after "Add Apple
// Watch", live (`sendMessage`) or queued, the phone's latest snapshot (the application context), and its
// wake (`WatchNudge`, which carries no data).

import Foundation
import WatchConnectivity
import NostromoKit

final class PhoneRelay: NSObject, WatchRelaying, WCSessionDelegate {

    /// The session activated, or the phone became reachable or not (main queue).
    var onReachability: ((Bool) -> Void)?
    /// The phone sent a pairing code (main queue).
    var onPairing: ((String, UInt64) -> Void)?
    /// The phone's application context: what it holds at activation, then every change (main queue).
    var onContext: (([String: Any]) -> Void)?
    /// The phone says something changed (main queue).
    var onWake: (() -> Void)?

    private let session = WCSession.default

    func activate() {
        session.delegate = self
        session.activate()
    }

    var isActivated: Bool { session.activationState == .activated }

    // MARK: - WatchRelaying

    var isReachable: Bool { session.activationState == .activated && session.isReachable }

    var hasContentPending: Bool { session.hasContentPending }

    func send(_ request: WatchRelayRequest) async -> Result<WatchRelayResponse, WatchRelayFailure> {
        guard let message = try? WatchRelay.message(for: request) else { return .failure(.refused) }
        guard isReachable else { return .failure(.phoneUnreachable) }
        return await withCheckedContinuation { continuation in
            session.sendMessage(message, replyHandler: { reply in
                continuation.resume(returning: WatchRelay.outcome(fromReply: reply))
            }, errorHandler: { error in
                // An answer too big for WatchConnectivity is not an absent phone.
                let tooLarge = (error as? WCError)?.code == .payloadTooLarge
                continuation.resume(returning: .failure(tooLarge ? .tooLarge : .phoneUnreachable))
            })
        }
    }

    func queue(_ request: WatchRelayRequest) {
        guard isActivated, let message = try? WatchRelay.message(for: request) else { return }
        session.transferUserInfo(message)
    }

    func cancelQueued() {
        for transfer in session.outstandingUserInfoTransfers where transfer.userInfo[WatchRelay.requestKey] != nil {
            transfer.cancel()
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
        // The held snapshot first, then the reachability that triggers a new request.
        deliver(context: session.receivedApplicationContext)
        reachabilityChanged()
    }

    func session(_ session: WCSession, didReceiveApplicationContext applicationContext: [String: Any]) {
        deliver(context: applicationContext)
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

    private func deliver(context: [String: Any]) {
        DispatchQueue.main.async { self.onContext?(context) }
    }

    private func received(_ message: [String: Any]) {
        if WatchNudge.isWake(message) {
            DispatchQueue.main.async { self.onWake?() }
            return
        }
        guard let payload = WatchLinkMessage.pairPayload(from: message) else { return }
        DispatchQueue.main.async { self.onPairing?(payload.code, payload.expiresAtMs) }
    }
}
