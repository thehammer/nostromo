// Nostromo iOS — WatchLink.swift
//
// The iPhone's side of WatchConnectivity for the Apple Watch app (`docs/device-watch.md`). The watch makes
// no network request of its own; this phone is its pipe for exactly what `WatchRelay` allows:
//
//   * "Add Apple Watch": the code the primary minted goes to the watch as `{code, expires_at_ms}`
//     (`sendMessage` when the watch is reachable, else `transferUserInfo`, cancelled at expiry);
//   * the watch's relay envelope: checked against the Kit allow-list, sent to the primary with THIS
//     phone's pinned session, and the exact status and body handed back (`WatchRelay.forward`, then `fittingLink`), whether
//     it came live (`sendMessage`) or was queued while this phone was away (`transferUserInfo`);
//   * the latest snapshot body (or "too large") goes into the application context, so the watch may get
//     it without asking; it is cleared when the watch is revoked or this phone unpairs;
//   * the watch's server-key probe (typed-code fallback): the primary's key fingerprint, read here, and
//     answered only when it is the key this phone has pinned (the one the code will be sent to);
//   * the wake (`WatchNudger` decides when; `{"refresh": true}` and nothing else), by a complication
//     transfer or an ordinary one, and word to the nudger that the watch asked for a snapshot.
//
// It never signs for the watch, never lends this phone's credential, and keeps nothing else: the watch's
// token passes through and is forgotten. Nothing here logs.

import Foundation
import Combine
import UIKit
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
    /// Bumped by `clearSnapshot()`, so a relay already in flight can't write the old snapshot back.
    @MainActor private var snapshotGeneration = 0
    /// Told when the watch asks for a snapshot and when it got one.
    @MainActor weak var nudger: WatchNudger?

    init(primary: @escaping @MainActor () -> Primary?) {
        self.primary = primary
        self.session = WCSession.isSupported() ? WCSession.default : nil
        super.init()
        session?.delegate = self
        session?.activate()
    }

    // MARK: - WatchCompanionLink

    /// The session once it has activated: before that it can neither send nor say anything about the watch.
    private var activeSession: WCSession? { session?.activationState == .activated ? session : nil }

    var isWatchPaired: Bool { activeSession?.isPaired ?? false }
    var isWatchAppInstalled: Bool { activeSession?.isWatchAppInstalled ?? false }

    func sendPairing(code: String, expiresAtMs: UInt64) -> Bool {
        guard let session = activeSession else { return false }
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
        return true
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

    // MARK: - Wake

    /// "Test in 20 seconds": asks for background time, so the phone can be locked first.
    @MainActor
    func testWake() {
        guard let nudger else { return }
        withBackgroundTime { await nudger.test() }
    }

    /// Runs `work` with the system asked to keep the app running until it is done.
    @MainActor
    private func withBackgroundTime(_ work: @escaping @MainActor () async -> Void) {
        var background = UIBackgroundTaskIdentifier.invalid
        let end = {
            guard background != .invalid else { return }
            UIApplication.shared.endBackgroundTask(background)
            background = .invalid
        }
        // Out of time: end the task, or the system ends the app.
        background = UIApplication.shared.beginBackgroundTask { end() }
        Task { @MainActor in
            await work()
            end()
        }
    }

    /// Forgets the snapshot WatchConnectivity is holding for the watch.
    @MainActor
    func clearSnapshot() {
        snapshotGeneration += 1
        try? session?.updateApplicationContext([:])
    }

    // MARK: - From the watch

    func session(_ session: WCSession, didReceiveMessage message: [String: Any],
                 replyHandler: @escaping ([String: Any]) -> Void) {
        Task { @MainActor [primary] in
            let askedAt = self.noteRequest(message)
            let target = primary()
            if WatchLinkMessage.isProbeRequest(message) {
                replyHandler(await self.probeReply(for: target))
            } else if let target {
                replyHandler(await self.relay(message, to: target, askedAt: askedAt))
            } else {
                replyHandler(WatchRelay.reply(failure: .notPaired))
            }
        }
    }

    /// The code will go out pinned to this phone's stored key, so the key the watch compares must be that
    /// one: a probed key that differs (or no pairing, or no pin) answers nothing.
    @MainActor
    private func probeReply(for target: Primary?) async -> [String: Any] {
        guard let target, let pin = target.pin else { return WatchLinkMessage.probeReply(fingerprint: nil) }
        let probed = try? await ServerKeyProbe().probe(host: target.server.host, port: target.server.port).get()
        return WatchLinkMessage.probeReply(
            fingerprint: probed?.fingerprint == pin.fingerprint ? pin.fingerprint : nil)
    }

    /// A snapshot request the watch queued while this phone was away. No reply: the answer reaches the watch
    /// as the application context. Only snapshots: a queued pairing would spend a code with nobody told.
    func session(_ session: WCSession, didReceiveUserInfo userInfo: [String: Any] = [:]) {
        Task { @MainActor [primary] in
            let askedAt = self.noteRequest(userInfo)
            guard WatchRelay.isSnapshot(userInfo), let target = primary() else { return }
            // Woken only to deliver this: ask for time to finish the request.
            self.withBackgroundTime { _ = await self.relay(userInfo, to: target, askedAt: askedAt) }
        }
    }

    /// The time of a snapshot request, noted whether or not it can be forwarded; nil for any other message.
    @MainActor
    private func noteRequest(_ message: [String: Any]) -> Date? {
        guard WatchRelay.isSnapshot(message) else { return nil }
        return nudger?.snapshotRequested()
    }

    @MainActor
    private func relay(_ message: [String: Any], to target: Primary, askedAt: Date?) async -> [String: Any] {
        let generation = snapshotGeneration
        let answer = await WatchRelay.forward(
            message: message, server: target.server, pin: target.pin,
            transport: TvURLSessionTransport(timeout: WatchRelay.forwardTimeout(message: message)))
        let reply = WatchRelay.fittingLink(answer)
        if let askedAt, WatchRelay.contextUpdate(message: message, reply: reply)?[WatchRelay.snapshotContextKey] != nil {
            nudger?.snapshotDelivered(askedAt: askedAt)
        }
        if generation == snapshotGeneration,
           let context = WatchRelay.contextUpdate(message: message, reply: reply) {
            do {
                try session?.updateApplicationContext(context)
            } catch let error as WCError where error.code == .payloadTooLarge {
                // The system's limit was lower than ours: tell the watch that instead.
                let tooLarge = WatchRelay.reply(failure: .tooLarge)
                try? session?.updateApplicationContext(tooLarge)
                return tooLarge
            } catch {
                // No watch to tell (unpaired, app removed, session inactive): the context is the only way.
            }
        }
        return reply
    }

    // MARK: - WCSessionDelegate

    func session(_ session: WCSession, activationDidCompleteWith activationState: WCSessionActivationState,
                 error: Error?) {
        Task { @MainActor [primary] in
            // A snapshot left from a pairing this phone no longer has (nothing could be cleared before now).
            if activationState == .activated {
                if primary() == nil { self.clearSnapshot() }
                self.nudger?.linkActivated()
            }
            self.objectWillChange.send()
        }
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

// MARK: - WatchWakeLink

// In an extension: the protocol is main-actor, and the class's WCSessionDelegate methods must not be.
extension WatchLink: WatchWakeLink {

    var isComplicationEnabled: Bool { activeSession?.isComplicationEnabled ?? false }

    var remainingComplicationTransfers: Int { activeSession?.remainingComplicationUserInfoTransfers ?? 0 }

    func cancelUndeliveredWakes() {
        for transfer in session?.outstandingUserInfoTransfers ?? [] where WatchNudge.isWake(transfer.userInfo) {
            transfer.cancel()
        }
    }

    func sendWake(_ message: [String: Any], by method: WatchWakeMethod) {
        guard let session = activeSession else { return }
        switch method {
        case .complication: _ = session.transferCurrentComplicationUserInfo(message)
        case .userInfo: _ = session.transferUserInfo(message)
        }
    }
}
