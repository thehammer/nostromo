#if !os(tvOS)
// Not compiled for tvOS: the Apple TV is read-only (no Secure Enclave key, no push, no state-changing sender).
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
// NostromoKit — CompanionPairingModel.swift
//
// "Add Apple Watch" on the iPhone (`docs/device-watch.md`, "Pairing a watch through the phone"):
//
//   eligible (a watch is paired, the watch app is installed)
//     -> this phone holds Act? no: "use a pairing code from a Mac", nothing is sent
//     -> fresh Face ID ("Add Apple Watch to Nostromo"; cancel sends nothing)
//     -> the signed pair-watch request (kind `pair_watch`, empty host and tag, body = a fresh nonce)
//     -> `device_watch_pairing` for that request: the watch is sent `{code, expires_at_ms}`, nothing else
//     -> `device_pair_outcome` (kind `watch`): paired / expired / failed
//
// The watch then redeems the code through this phone (`WatchRelay`); the phone never signs for the
// watch and keeps nothing of its credential.

import Foundation
import Combine
import Security

/// The phone's side of WatchConnectivity, as this model needs it. The real one wraps `WCSession`.
public protocol WatchCompanionLink: AnyObject {
    var isWatchPaired: Bool { get }
    var isWatchAppInstalled: Bool { get }
    /// Sends the watch `{code, expires_at_ms}` (`WatchLinkMessage.pair`) and nothing else. False: nothing was
    /// handed to WatchConnectivity (the session is not active).
    func sendPairing(code: String, expiresAtMs: UInt64) -> Bool
}

public enum CompanionPairingCopy {
    public static let addRow = "Add Apple Watch"
    public static let faceIDReason = "Add Apple Watch to Nostromo"
    public static let needsAct = "This iPhone needs Act to add a watch: use a pairing code from a Mac"
    public static let requesting = "Asking Nostromo for a code…"
    public static let finishOnWatch = "Finish on your Apple Watch"
    public static let expired = "That code has expired. Try again."

    public static func paired(name: String) -> String { "Added \(name)" }

    /// Why the primary refused, in words. No wire code reaches the screen.
    public static func failed(_ reason: ActRefusalReason?) -> String {
        switch reason {
        case .notAct?, .revoked?:    return needsAct
        case .rateLimited?:          return "Too many tries. Wait a minute and try again."
        case .expired?, .clockSkew?: return "That took too long to send. Try again."
        case .badProof?:             return "That request couldn't be verified. Try again."
        default:                     return "Couldn't add the watch. Try again."
        }
    }

    public static let notConnected = "Not connected to Nostromo. Try again."
    /// The primary cancels a watch's code when this phone's connection drops.
    public static let connectionLost = "Lost the connection to Nostromo. Keep Nostromo open until your watch finishes, and try again."
    public static let watchNotReachable = "Couldn't reach your Apple Watch. Try again."
}

@MainActor
public final class CompanionPairingModel: ObservableObject {

    public enum State: Equatable {
        case idle
        case authenticating
        /// Signed and sent; waiting for the code.
        case requesting
        /// The watch has the code; waiting for it to redeem.
        case sentToWatch
        case paired(name: String)
        case expired
        case failed(String)
    }

    @Published public private(set) var state: State = .idle

    private let transport: any DaemonTransport
    private let client: DeviceActClient
    private let store: DeviceActStore
    private let session: ActSession
    private let link: any WatchCompanionLink
    private let makeNonce: () -> String
    /// The action id of the request in flight: the `device_watch_pairing` it is answered with names it.
    private var pendingRequest: String?
    private var cancellables = Set<AnyCancellable>()

    public init(transport: any DaemonTransport, client: DeviceActClient, store: DeviceActStore,
                session: ActSession, link: any WatchCompanionLink,
                makeNonce: @escaping () -> String = CompanionPairingModel.randomNonce) {
        self.transport = transport
        self.client = client
        self.store = store
        self.session = session
        self.link = link
        self.makeNonce = makeNonce
        transport.framePublisher
            .receive(on: RunLoop.main)
            .sink { [weak self] frame in MainActor.assumeIsolated { self?.handle(frame) } }
            .store(in: &cancellables)
        transport.connectedPublisher
            .removeDuplicates()
            .receive(on: RunLoop.main)
            .sink { [weak self] up in MainActor.assumeIsolated { self?.connectionChanged(up) } }
            .store(in: &cancellables)
    }

    /// The row is shown: a watch is paired with this phone and has the Nostromo app.
    public var isOffered: Bool { link.isWatchPaired && link.isWatchAppInstalled }

    /// This phone holds Act on a primary that serves it: only such a phone may mint a watch.
    public var holdsAct: Bool { store.tier == .act && store.canAct && client.primaryServesAct }

    public var isBusy: Bool {
        switch state {
        case .authenticating, .requesting, .sentToWatch: return true
        default: return false
        }
    }

    public func addWatch() async {
        guard !isBusy else { return }
        guard holdsAct else {
            state = .failed(CompanionPairingCopy.needsAct)
            return
        }
        state = .authenticating
        guard let context = await session.authenticateForAllow(reason: CompanionPairingCopy.faceIDReason) else {
            state = .idle
            return
        }
        defer { context.invalidate() }
        guard await session.waitUntilActive() else {
            state = .idle
            return
        }
        // Face ID takes seconds: the grant or the link may have gone meanwhile.
        guard holdsAct, let signer = session.signer(with: context) else {
            state = .failed(CompanionPairingCopy.needsAct)
            return
        }
        guard let message = try? client.signPairWatch(nonce: makeNonce(), signer: signer) else {
            state = .failed(CompanionPairingCopy.failed(nil))
            return
        }
        guard client.transmitPairWatch(message) == nil else {
            state = .failed(CompanionPairingCopy.notConnected)
            return
        }
        pendingRequest = message.proof.actionId
        state = .requesting
    }

    /// Back to the row (after a result was read).
    public func reset() {
        guard !isBusy else { return }
        state = .idle
    }

    /// 16 random bytes, base64url without padding.
    nonisolated public static func randomNonce() -> String {
        var bytes = [UInt8](repeating: 0, count: 16)
        if SecRandomCopyBytes(kSecRandomDefault, bytes.count, &bytes) != errSecSuccess {
            bytes = (0..<16).map { _ in UInt8.random(in: .min ... .max) }
        }
        return ActProof.base64url(Data(bytes))
    }

    // MARK: - Frames

    func handle(_ frame: HostedServerMsg) {
        switch frame.msg {
        case .deviceWatchPairing(let pairing):
            guard state == .requesting, pairing.requestId == pendingRequest else { return }
            pendingRequest = nil
            state = link.sendPairing(code: pairing.code, expiresAtMs: pairing.expiresAtMs)
                ? .sentToWatch : .failed(CompanionPairingCopy.watchNotReachable)
        case .devicePairOutcome(let outcome):
            // Only once the watch has the code: an earlier request's `cancelled` comes before it.
            guard state == .sentToWatch, outcome.kind == nil || outcome.kind == "watch" else { return }
            switch outcome.outcome {
            case .paired:               state = .paired(name: outcome.name ?? "Apple Watch")
            case .expired, .cancelled:  state = .expired
            default:                    state = .failed(CompanionPairingCopy.failed(nil))
            }
        case .deviceActResult(let result):
            guard state == .requesting, result.actionId == pendingRequest, result.state == .refused else { return }
            pendingRequest = nil
            state = .failed(CompanionPairingCopy.failed(result.reason))
        default:
            break
        }
    }

    /// The primary drops the request, and any code it minted, with this phone's connection: say so rather
    /// than wait for an answer that cannot come.
    private func connectionChanged(_ up: Bool) {
        guard !up, state == .requesting || state == .sentToWatch else { return }
        pendingRequest = nil
        state = .failed(CompanionPairingCopy.connectionLost)
    }
}
#endif
