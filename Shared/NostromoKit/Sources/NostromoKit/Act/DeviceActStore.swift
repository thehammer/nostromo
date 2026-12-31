#if !os(tvOS)
// Not compiled for tvOS: the Apple TV is read-only (no Secure Enclave key, no push, no state-changing sender).
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
// NostromoKit — DeviceActStore.swift
//
// Where this device's own Act grant stands, and the grant's confirmation (step 2 of three):
//
//   1. a human on the Mac raises Act for this device → an offer frame (grant id, challenge,
//      expiry); the primary sends it again when the device connects, so the same offer may arrive
//      more than once and one that arrives while Act is already held must not disturb it;
//   2. here: the operator passes Face ID or the passcode (this is the grant's prompt, it does not
//      open an Act session), the key is made in the Secure Enclave, the grant bytes are signed
//      with it and sent; if the primary answers anything but Act with this key's id, the key is
//      deleted;
//   3. the personal satellite's human accepts the key.
//
// Withdrawal, revocation and un-pairing delete the key and end the Act session.
//
// Key mismatch: if the primary says Act is held under a key id that is not this device's own (the
// registered key was confirmed by another device, or this device holds no key), nothing is sent,
// the alarm is shown, and an offer that arrives is offered for confirming (which voids the other
// key's grant) and the grant can be withdrawn. It is never read as "Act is on".
//
// A read of this device's own key has three outcomes besides a key: ABSENT (nothing is stored),
// LOCKED (the Keychain item is `WhenPasscodeSetThisDeviceOnly`: unreadable while the phone is locked)
// and BROKEN (the read keeps failing on an unlocked phone with the app in the foreground: a corrupt
// blob, a decode or entitlement error). Locked is neutral: no alarm, no Withdraw, nothing deleted,
// read again when the app is active and when protected data becomes available. Broken is a state the
// operator can leave: acting is off, Withdraw is offered (it deletes the unusable blob), nothing
// deletes it by itself, and the mismatch alarm still shows for a key id other than the last one read.
// Broken needs two failed reads in a row, the second on the next run-loop turn, so a read that loses
// a race with the unlock is never shown as broken.

import Foundation
import Combine
import LocalAuthentication
import Security
#if canImport(UIKit)
import UIKit
#endif

@MainActor
public final class DeviceActStore: ObservableObject {

    /// An open raise: sign the grant and confirm before `expiresAt`.
    public struct PendingOffer: Equatable {
        public let grantId: String
        public let challenge: String
        public let expiresAt: Date?
    }

    /// What the screen warns about.
    public enum Alert: Equatable {
        /// Two devices answered one raise: Act was voided.
        case contested
        /// The raise was not confirmed in time.
        case lapsed
        /// Act is held under a key that is not this device's own.
        case keyMismatch
    }

    /// How the last `confirm` went.
    public enum ConfirmOutcome: Equatable {
        /// The signed confirmation went to the primary; its answer is the next state.
        case sent(keyId: String)
        case cancelled
        case expired
        case noOffer
        /// Nothing was sent (not connected, not in the foreground, ...) or no key could be made.
        case failed
    }

    @Published public private(set) var tier: ActTier = .watch
    /// The key id the primary has for this device, nil when there is none.
    @Published public private(set) var registeredKeyId: String?
    /// The personal satellites that accepted this device's current key.
    @Published public private(set) var hostsAccepted: [String] = []
    @Published public private(set) var pendingOffer: PendingOffer?
    /// The key id of this device's own key, nil when it holds none.
    @Published public private(set) var ownKeyId: String?
    /// The display fingerprint of this device's own key (what a human compares with the Mac's), nil
    /// when it holds none or cannot vouch for one: it is cleared when the key is broken or gone, and
    /// kept (as last read) while the key is only locked. Views read this; none loads a key.
    @Published public private(set) var keyFingerprint: String?
    /// The key could not be read at the last look and that is expected to pass (the phone is locked:
    /// its Keychain item is `WhenPasscodeSetThisDeviceOnly`; or the app is not active; or a first
    /// failure that a second read has not yet confirmed). A state of its own: it is never a key
    /// mismatch, never deletes anything, and only disables acting until the key reads again.
    @Published public private(set) var keyUnreadable = false
    /// The key could not be read on an unlocked phone, twice in a row, with the app active: the blob
    /// is unusable. Acting is off and Withdraw is offered; nothing is deleted until the operator does.
    @Published public private(set) var keyBroken = false
    @Published private var serverAlert: ActAlert?

    /// The primary's time, for stamping actions. Fed from `server_time_ms` of every frame that has it.
    public let clock: ActClock

    private let transport: any DaemonTransport
    private let actClient: DeviceActClient
    private let session: ActSession
    private let keyStore: any ActKeyStore
    private let authenticator: any ActAuthenticator
    private let credential: () -> DeviceCredential?
    private let now: () -> Date
    private let keyPolicy: ActKeyPolicy
    private let protectedDataIsAvailable: @MainActor () -> Bool
    private var subscription: AnyCancellable?
    private var keyRetries: [AnyCancellable] = []
    /// Set while a confirmation is out: the id of the key it carries.
    private var awaitingAnswerFor: String?
    /// The id of the last key of this device that was deleted: the primary may still name it for a
    /// while, and that is this device's own withdrawal, not another device's key.
    private var deletedOwnKeyId: String?
    private var confirming = false
    /// The grant's confirmation is out: Face ID, signing or sending.
    var isConfirming: Bool { confirming }
    /// Reads in a row that failed in a way only a broken key explains; one is a doubt, two a verdict.
    private var brokenReads = 0

    public init(transport: any DaemonTransport, client: DeviceActClient, session: ActSession,
                keyStore: any ActKeyStore, authenticator: any ActAuthenticator, clock: ActClock,
                credential: @escaping () -> DeviceCredential?, keyPolicy: ActKeyPolicy = .current,
                protectedDataAvailable: AnyPublisher<Void, Never> = DeviceActStore.systemProtectedDataAvailable,
                isProtectedDataAvailable: @escaping @MainActor () -> Bool = DeviceActStore.systemIsProtectedDataAvailable,
                now: @escaping () -> Date = Date.init) {
        self.transport = transport
        self.actClient = client
        self.session = session
        self.keyStore = keyStore
        self.authenticator = authenticator
        self.clock = clock
        self.credential = credential
        self.keyPolicy = keyPolicy
        self.protectedDataIsAvailable = isProtectedDataAvailable
        self.now = now
        refreshOwnKey()
        // A key the phone could not read (locked) is read again when the app is active, and when
        // protected data becomes available.
        keyRetries = [
            // `$scenePhase` publishes before the property changes: the phase it says is passed on.
            session.$scenePhase.removeDuplicates().filter { $0 == .active }
                .sink { [weak self] _ in MainActor.assumeIsolated { self?.readOwnKey(appActive: true, isRetry: false) } },
            protectedDataAvailable.receive(on: RunLoop.main)
                .sink { [weak self] in MainActor.assumeIsolated { self?.refreshOwnKey() } },
        ]
        subscription = transport.framePublisher
            .receive(on: RunLoop.main)
            .sink { [weak self] frame in
                MainActor.assumeIsolated { self?.handle(frame) }
            }
    }

    // MARK: - What the screen reads

    /// This device's own name, for the sentences that name it.
    public var deviceName: String { credential()?.name ?? "device" }

    /// Whether the primary's key for this device is this device's own.
    public var keyMatches: Bool { registeredKeyId != nil && registeredKeyId == ownKeyId }

    /// Whether this device may act: Act is held and under its own key.
    public var canAct: Bool { tier == .act && keyMatches && !keyUnreadable && !keyBroken }

    /// Why acting is off for a reason that is not an alarm: nil unless Act is held and the key
    /// cannot be used now (locked, or broken with no mismatch alarm to say it instead).
    public var actDisabledReason: String? {
        guard tier == .act else { return nil }
        if keyUnreadable { return ActCopy.unlockToSend(device: deviceName) }
        return keyBrokenNotice
    }

    /// The plain message for a broken key (nil in every other state, and while a mismatch alarm says
    /// its own thing). Screens that offer Withdraw for a broken key show it beside the button.
    public var keyBrokenNotice: String? {
        tier == .act && keyBroken && alert != .keyMismatch ? ActCopy.keyUnusable(device: deviceName) : nil
    }

    /// Whether the screen may offer Withdraw at all: Act is held and the key is not merely locked.
    /// The one rule (`withdraw()` does nothing while locked, and withdrawing then would delete the
    /// real key). A broken key is not locked: Withdraw is how it is removed so it can be granted again.
    public var canWithdraw: Bool { tier == .act && !keyUnreadable }

    /// Whether the screen offers Withdraw as the remedy for a problem: a mismatch, or a broken key.
    /// Derived from `canWithdraw`, so the two cannot disagree about a locked key.
    public var offersWithdraw: Bool { canWithdraw && (alert == .keyMismatch || keyBroken) }

    public var alert: Alert? {
        // A locked key says nothing. A broken one says nothing about a key id never read from it, but
        // a key id other than the last one read is as much a mismatch as with a readable key.
        if tier == .act, !keyUnreadable, let registeredKeyId, registeredKeyId != ownKeyId,
           registeredKeyId != deletedOwnKeyId, !(keyBroken && ownKeyId == nil) {
            return .keyMismatch
        }
        switch serverAlert {
        case .contested: return .contested
        case .lapsed:    return .lapsed
        case .unknown, nil: return nil
        }
    }

    /// The offer, if it can still be confirmed and is worth confirming: not once this device holds
    /// Act with its own key, and not past its expiry.
    public var actionableOffer: PendingOffer? {
        guard let offer = pendingOffer, !canAct else { return nil }
        if let expiresAt = offer.expiresAt, expiresAt <= now() { return nil }
        return offer
    }

    // MARK: - Frames

    public func handle(_ frame: HostedServerMsg) {
        switch frame.msg {
        case .deviceActState(let state) where frame.host == nil:
            apply(state)
        case .deviceActOffer(let offer) where frame.host == nil:
            apply(offer)
        case .deviceActResult(let result):
            clock.sync(serverTimeMs: result.serverTimeMs)
        case .unauthorized, .deviceUnpaired:
            unpaired()
        default:
            break
        }
    }

    // MARK: - Grant

    /// Step 2: the operator passes Face ID or the passcode, a key is made in the enclave, the grant
    /// bytes are signed with it and sent. This prompt is the grant's own; it opens no Act session.
    @discardableResult
    public func confirm(offer: PendingOffer) async -> ConfirmOutcome {
        if let expiresAt = offer.expiresAt, expiresAt <= now() { return .expired }
        guard let credential = credential(), !confirming else { return .failed }
        confirming = true
        defer { confirming = false }
        guard let context = await authenticator.authenticate(reason: ActCopy.grantReason) else {
            return .cancelled
        }
        defer { context.invalidate() }
        // The raise may have lapsed while the sheet was up.
        if let expiresAt = offer.expiresAt, expiresAt <= now() { return .expired }
        // The sheet leaves the app `.inactive` until it is gone: the confirmation is sent after that.
        guard await session.waitUntilActive() else { return .failed }
        guard let signer = try? keyStore.create(policy: keyPolicy, context: context) else {
            // A failed creation has already replaced (deleted) the old key.
            deleteKey()
            return .failed
        }
        let keyId = ActFingerprint.keyId(signer.publicKeyX963)
        guard let bytes = try? ActProof.grantBytes(deviceId: credential.deviceId, grantId: offer.grantId,
                                                   challenge: offer.challenge, keyId: keyId),
              let signature = try? signer.sign(bytes) else {
            deleteKey()
            return .failed
        }
        ownKeyId = keyId
        keyFingerprint = ActFingerprint.display(signer.publicKeyX963)
        markKeyReadable()   // a key was just made and is in hand: whatever stood before is gone
        awaitingAnswerFor = keyId
        if actClient.confirmGrant(grantId: offer.grantId, publicKey: signer.publicKeyX963,
                                  signature: signature) != nil {
            // Nothing went: a key the primary never heard of is no use to anyone.
            awaitingAnswerFor = nil
            deleteKey()
            return .failed
        }
        return .sent(keyId: keyId)
    }

    /// The operator withdraws this device's Act from here: the key goes and the session ends. The
    /// grant itself is ended on the Mac (or by revoking the device there).
    public func withdraw() {
        guard !keyUnreadable else { return }
        // A broken key that was never read has no id of its own to remember: the key the primary
        // names is most likely it, and naming it must not read as another device's after this.
        if keyBroken, ownKeyId == nil, let registeredKeyId { deletedOwnKeyId = registeredKeyId }
        deleteKey()
        pendingOffer = nil
        session.tierChanged(to: .watch)
    }

    /// The device is un-paired or revoked: everything about Act goes.
    public func unpaired() {
        deleteKey()
        pendingOffer = nil
        tier = .watch
        registeredKeyId = nil
        hostsAccepted = []
        serverAlert = nil
        session.unpaired()
    }

    // MARK: - Private

    private func apply(_ state: DeviceActStateWire) {
        clock.sync(serverTimeMs: state.serverTimeMs)
        let confirmedKeyId = awaitingAnswerFor   // the key id of a confirmation still unanswered
        // The tier of a raise that is still open says nothing of the confirmation just sent.
        if state.tier != .pending { awaitingAnswerFor = nil }
        tier = state.tier
        registeredKeyId = state.keyId
        hostsAccepted = state.hostsAccepted
        serverAlert = state.alert
        switch state.tier {
        case .act:
            if let confirmedKeyId, state.keyId != confirmedKeyId { deleteKey() }
            if keyUnreadable {
                session.lock(reason: .keyUnreadable)
            } else if keyBroken {
                session.lock(reason: .keyBroken)
            } else if keyMatches {
                pendingOffer = nil
            } else {
                // Act is held under a key that is not this device's own: nothing may sign.
                session.lock(reason: .keyMismatch)
            }
        case .watch:
            deleteKey()
            session.tierChanged(to: .watch)
        case .pending:
            session.tierChanged(to: .pending)
        case .unknown:
            if confirmedKeyId != nil { deleteKey() }
            session.tierChanged(to: .unknown)
        }
    }

    private func apply(_ offer: DeviceActOfferWire) {
        // Holding Act with its own key, the device ignores an offer; the same offer twice is one.
        guard !canAct else { return }
        let next = PendingOffer(grantId: offer.grantId, challenge: offer.challenge, expiresAt: offer.expiresAt)
        if pendingOffer != next { pendingOffer = next }
    }

    private func deleteKey() {
        if (try? keyStore.delete()) != nil { markKeyReadable() }
        if let ownKeyId { deletedOwnKeyId = ownKeyId }
        ownKeyId = nil
        keyFingerprint = nil
        awaitingAnswerFor = nil
    }

    /// Reads the key: "none", "cannot read it now" and "cannot be used" are different. Public so a
    /// test (and the app, if it ever needs to) can look again; the store itself looks at launch, when
    /// the app becomes active and when protected data becomes available.
    public func refreshOwnKey() {
        readOwnKey(appActive: session.scenePhase == .active, isRetry: false)
    }

    private func readOwnKey(appActive: Bool, isRetry: Bool) {
        do {
            let signer = try keyStore.load(context: LAContext())
            ownKeyId = signer.map { ActFingerprint.keyId($0.publicKeyX963) }
            keyFingerprint = signer.map { ActFingerprint.display($0.publicKeyX963) }
            markKeyReadable()
        } catch {
            // The key may be there; `ownKeyId` keeps what was last read.
            if Self.isLocked(error) || !appActive || !protectedDataIsAvailable() {
                brokenReads = 0
                keyBroken = false
                keyUnreadable = true
            } else if !keyBroken {
                if isRetry, brokenReads >= 1 {
                    keyBroken = true
                    keyUnreadable = false
                    keyFingerprint = nil   // read from a blob that cannot be used: it vouches for nothing
                } else {
                    // The first such failure only counts: a second, on the next run-loop turn, decides.
                    keyUnreadable = true
                    if brokenReads == 0 {
                        brokenReads = 1
                        RunLoop.main.perform { [weak self] in
                            MainActor.assumeIsolated {
                                guard let self else { return }
                                self.readOwnKey(appActive: self.session.scenePhase == .active, isRetry: true)
                            }
                        }
                    }
                }
            }
        }
        guard tier == .act else { return }
        if keyUnreadable {
            session.lock(reason: .keyUnreadable)
        } else if keyBroken {
            session.lock(reason: .keyBroken)
        } else if !keyMatches {
            session.lock(reason: .keyMismatch)
        }
    }

    private func markKeyReadable() {
        keyUnreadable = false
        keyBroken = false
        brokenReads = 0
    }

    /// `errSecInteractionNotAllowed`: the Keychain item is not available now (the phone is locked).
    private static func isLocked(_ error: Error) -> Bool {
        if case ActKeyError.keychain(let status) = error { return status == errSecInteractionNotAllowed }
        let ns = error as NSError
        return ns.domain == NSOSStatusErrorDomain && ns.code == Int(errSecInteractionNotAllowed)
    }

    /// `UIApplication.shared.isProtectedDataAvailable`; true where there is no UIKit (the Mac).
    public static func systemIsProtectedDataAvailable() -> Bool {
        #if canImport(UIKit) && !os(watchOS)
        return UIApplication.shared.isProtectedDataAvailable
        #else
        return true
        #endif
    }

    /// `UIApplication.protectedDataDidBecomeAvailableNotification`, by its raw name so the Kit needs no
    /// UIKit (and builds for the Mac, where it is simply never posted).
    public nonisolated static var systemProtectedDataAvailable: AnyPublisher<Void, Never> {
        NotificationCenter.default
            .publisher(for: Notification.Name("UIApplicationProtectedDataDidBecomeAvailable"))
            .map { _ in () }
            .eraseToAnyPublisher()
    }
}
#endif
