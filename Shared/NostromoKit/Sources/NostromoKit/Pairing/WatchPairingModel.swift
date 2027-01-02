// NostromoKit — WatchPairingModel.swift
//
// The Apple Watch's pairing, on the watch. The watch is its own device (kind `watch`, its own token, View
// tier) paired THROUGH the iPhone, and it never talks to the primary itself: the one request it makes,
// `POST /v1/watch/pair`, goes to the phone as a `WatchRelay` envelope and the phone sends it on with its
// own pinned session.
//
//   Pair with your iPhone   the phone ("Add Apple Watch") sends `{code, expires_at_ms}`; the watch redeems
//                           it at once (the phone vouches for the primary it is pinned to)
//   Use a pairing code      a Mac's code typed on the watch: the phone reads the primary's key first and
//                           the watch shows it to compare with the Mac BEFORE the code is sent
//
// The credential (`device_id`, token, the primary's name; no address and no pin: the watch never
// connects) is kept in the watch's own Keychain group, `WhenPasscodeSetThisDeviceOnly`: turning the
// watch's passcode off deletes it (PRD), and it never syncs or reaches a backup.
//
// It also can't be read while the watch is locked, and a background wake can happen then. "Cannot read
// now" is its own answer and state (`.unknown`), never "not paired": nothing is deleted or offered until
// a later read says which it is.

import Foundation
import Security

/// The watch's side of WatchConnectivity. The real one wraps `WCSession`; tests use a fake.
public protocol WatchRelaying: AnyObject {
    var isReachable: Bool { get }
    func send(_ request: WatchRelayRequest) async -> Result<WatchRelayResponse, WatchRelayFailure>
    /// The primary's key as the phone read it, 16 hex digits in four groups (`4F2A 91C3 7B10 E5D2`).
    func probeServerKey() async -> Result<String, WatchRelayFailure>
    /// Leaves a request for the phone to send when it next wakes (`transferUserInfo`). No reply comes.
    func queue(_ request: WatchRelayRequest)
    /// Withdraws every queued request not yet delivered.
    func cancelQueued()
    /// WatchConnectivity still holds something it has not delivered to the app.
    var hasContentPending: Bool { get }
}

public extension WatchRelaying {
    var hasContentPending: Bool { false }
}

/// What the watch keeps of its pairing.
public struct WatchCredential: Codable, Equatable, Sendable, CustomStringConvertible {
    public let deviceId: String
    public let token: String
    public let primaryName: String

    public init(deviceId: String, token: String, primaryName: String) {
        self.deviceId = deviceId
        self.token = token
        self.primaryName = primaryName
    }

    /// Never the token.
    public var description: String { "WatchCredential(deviceId: \(deviceId), primaryName: \(primaryName))" }
}

/// What a read of the store said.
public enum WatchCredentialRead: Equatable, Sendable {
    case found(WatchCredential)
    /// Definitely none.
    case notFound
    /// Can't tell now (the watch is locked, or the Keychain failed).
    case unavailable
}

public protocol WatchCredentialStoring: AnyObject {
    /// Whether `save` can keep a credential at all. Checked before a code is spent: the primary creates the
    /// device when the code is redeemed, so a credential that can't be kept would leave it orphaned.
    var canStore: Bool { get }
    func read() -> WatchCredentialRead
    func save(_ credential: WatchCredential) throws
    func clear()
}

extension WatchCredentialStoring {
    public var canStore: Bool { true }

    /// The credential, when it can be read and there is one.
    public func load() -> WatchCredential? {
        if case .found(let credential) = read() { return credential }
        return nil
    }
}

public enum WatchCredentialStoreError: Error, Equatable {
    case keychain(OSStatus)
}

/// The watch's credential in its own Keychain group: one generic-password item, passcode-set only.
public final class KeychainWatchCredentialStore: WatchCredentialStoring {
    static let service = "com.hammer.nostromo.watch.credential"
    static let account = "watch"

    private let accessGroup: String?
    private let passcodeSet: () -> Bool

    /// `passcodeSet`: whether this device has a passcode. The watch app asks the system; Kit can't, because
    /// it is compiled for tvOS too, where that API is unavailable.
    public init(accessGroup: String? = nil, passcodeSet: @escaping () -> Bool) {
        self.accessGroup = accessGroup
        self.passcodeSet = passcodeSet
    }

    /// `WhenPasscodeSetThisDeviceOnly` items can't be added on a device without a passcode.
    public var canStore: Bool { passcodeSet() }

    public func read() -> WatchCredentialRead {
        var query = baseQuery()
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var item: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &item)
        return Self.result(status: status, item: item as? Data)
    }

    /// Only a missing item, or one that will never decode, is `notFound`.
    static func result(status: OSStatus, item: Data?) -> WatchCredentialRead {
        if status == errSecItemNotFound { return .notFound }
        guard status == errSecSuccess, let item else { return .unavailable }
        guard let credential = try? JSONDecoder().decode(WatchCredential.self, from: item) else { return .notFound }
        return .found(credential)
    }

    public func save(_ credential: WatchCredential) throws {
        let data = try JSONEncoder().encode(credential)
        SecItemDelete(baseQuery() as CFDictionary)
        let status = SecItemAdd(addQuery(for: data) as CFDictionary, nil)
        guard status == errSecSuccess else { throw WatchCredentialStoreError.keychain(status) }
    }

    public func clear() {
        SecItemDelete(baseQuery() as CFDictionary)
    }

    func addQuery(for data: Data) -> [String: Any] {
        var query = baseQuery()
        query[kSecValueData as String] = data
        query[kSecAttrAccessible as String] = kSecAttrAccessibleWhenPasscodeSetThisDeviceOnly
        return query
    }

    private func baseQuery() -> [String: Any] {
        var query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: Self.service,
            kSecAttrAccount as String: Self.account,
            kSecAttrSynchronizable as String: false,
        ]
        if let accessGroup { query[kSecAttrAccessGroup as String] = accessGroup }
        return query
    }
}

public enum WatchPairingCopy {
    public static let expired = "That code has expired"
    public static let wrongCode = "That code is not right"
    public static let tooManyTries = "Too many tries: get a new code"
    public static let cantReachNostromo = "Can't reach Nostromo"
    public static let secureConnectionNeeded = "Secure connection needed"
    public static let snapshotTooLarge = "Too much to show here yet"
    public static let phoneNotReachable = "iPhone not reachable"
    public static let phoneNotReachableToPair = "iPhone not reachable. Keep it nearby to pair."
    public static let removed = "This Apple Watch was removed from Nostromo"
    public static let pairWithPhone = "Pair with your iPhone"
    public static let pairWithPhoneHint = "Open Nostromo on your iPhone ▸ Settings ▸ Devices ▸ Add Apple Watch"
    public static let useCode = "Use a pairing code"
    public static let paired = "Paired"
    public static let openOnPhone = "Open on iPhone"
    public static let compareKey = "Check this matches the server key on your Mac"
    public static let needsPasscode = "Set a passcode on this Apple Watch to pair"
    public static let unlockToContinue = "Unlock your Apple Watch"
}

@MainActor
public final class WatchPairingModel: ObservableObject {

    public enum State: Equatable {
        /// The credential can't be read now, so it is not known whether this watch is paired.
        case unknown
        case notPaired
        /// Typed code: asking the phone for the primary's key.
        case checkingKey
        /// Typed code: the key is shown; the code has not been sent.
        case compareKey(fingerprint: String)
        case redeeming
        case paired(primaryName: String)
        case removed
    }

    /// Which way a code reached the watch (the "iPhone not reachable" line differs).
    private enum Entry { case phone, typed }

    @Published public private(set) var state: State
    /// The last refusal, in words; nil when none.
    @Published public private(set) var message: String?
    /// The pairing's credential; set before `state` says paired.
    private(set) var credential: WatchCredential?

    /// What the watch asks to be called. The primary names every watch "Apple Watch" anyway.
    public static let deviceName = "Apple Watch"

    private let relay: any WatchRelaying
    private let store: any WatchCredentialStoring
    private let nowMs: () -> UInt64

    public init(relay: any WatchRelaying, store: any WatchCredentialStoring,
                nowMs: @escaping () -> UInt64 = { UInt64(max(0, Date().timeIntervalSince1970 * 1000)) }) {
        self.relay = relay
        self.store = store
        self.nowMs = nowMs
        state = .unknown
        reread()
    }

    /// Reads the store again while the answer is still `unknown`: called on each wake and activation.
    public func reread() {
        guard state == .unknown else { return }
        switch store.read() {
        case .found(let found):
            credential = found
            state = .paired(primaryName: found.primaryName)
        case .notFound:
            state = .notPaired
        case .unavailable:
            break
        }
    }

    /// `POST /v1/watch/pair` with `{"code", "name"}`: no token, no kind (the primary forces `watch`).
    public static func pairRequest(code: String) -> WatchRelayRequest {
        // Sorted keys: the same code always gives the same bytes (`WatchRelayRequest` equality compares them).
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        let body = (try? encoder.encode(PairBody(code: code, name: deviceName))) ?? Data()
        return WatchRelayRequest(method: "POST", path: WatchRelay.pairPath,
                                 headers: ["Content-Type": "application/json", "Accept": "application/json"],
                                 body: body)
    }

    // MARK: - Pair with your iPhone

    /// The phone sent a code after "Add Apple Watch". A code past its expiry is dropped unsent.
    public func receivedPhonePairing(code: String, expiresAtMs: UInt64) async {
        // Already paired, or maybe: a stray code would mint a second device and orphan this one.
        reread()
        guard state != .unknown, state != .redeeming, !isPaired else { return }
        guard nowMs() < expiresAtMs else {
            message = WatchPairingCopy.expired
            return
        }
        await redeem(code: code, entry: .phone)
    }

    // MARK: - Use a pairing code

    /// Step 1: the primary's key, read by the phone, to compare with the Mac's. Sends no code.
    public func checkServerKey() async {
        reread()
        guard state != .unknown else { return }
        guard store.canStore else {
            message = WatchPairingCopy.needsPasscode
            return
        }
        guard relay.isReachable else {
            message = WatchPairingCopy.phoneNotReachableToPair
            return
        }
        message = nil
        state = .checkingKey
        let result = await relay.probeServerKey()
        guard state == .checkingKey else { return }  // cancelled meanwhile
        switch result {
        case .success(let fingerprint):
            state = .compareKey(fingerprint: fingerprint)
        case .failure(let failure):
            state = .notPaired
            message = failure == .phoneUnreachable ? WatchPairingCopy.phoneNotReachableToPair
                                                   : WatchPairingCopy.cantReachNostromo
        }
    }

    /// Step 2, only once the key was shown: the code goes to the primary through the phone.
    public func confirmKeyAndPair(code: String) async {
        guard case .compareKey = state else { return }
        await redeem(code: code.trimmingCharacters(in: .whitespacesAndNewlines), entry: .typed)
    }

    public func cancel() {
        switch state {
        case .checkingKey, .compareKey: state = .notPaired
        default: break
        }
    }

    // MARK: - Removed

    /// The primary no longer knows this watch: the token is deleted and the watch says so.
    public func removed() {
        store.clear()
        credential = nil
        message = nil
        state = .removed
    }

    public func acknowledgeRemoved() {
        if state == .removed { state = .notPaired }
    }

    // MARK: - Private

    private struct PairBody: Encodable {
        let code: String
        let name: String
    }

    private struct PairAnswer: Decodable {
        struct Primary: Decodable { let name: String }
        let device_id: String
        let token: String
        let primary: Primary
    }

    private var isPaired: Bool {
        if case .paired = state { return true }
        return false
    }

    private func redeem(code: String, entry: Entry) async {
        guard store.canStore else {
            refuse(WatchPairingCopy.needsPasscode)
            return
        }
        let phoneNotReachable = entry == .typed ? WatchPairingCopy.phoneNotReachableToPair
                                                : WatchPairingCopy.phoneNotReachable
        guard relay.isReachable else {
            refuse(phoneNotReachable)
            return
        }
        message = nil
        state = .redeeming
        switch await relay.send(Self.pairRequest(code: code)) {
        case .success(let response):
            handle(response)
        case .failure(.phoneUnreachable):
            refuse(phoneNotReachable)
        case .failure:
            refuse(WatchPairingCopy.cantReachNostromo)
        }
    }

    private func handle(_ response: WatchRelayResponse) {
        switch response.status {
        case 200:
            guard let answer = try? JSONDecoder().decode(PairAnswer.self, from: response.body) else {
                return refuse(WatchPairingCopy.cantReachNostromo)
            }
            let paired = WatchCredential(deviceId: answer.device_id, token: answer.token,
                                         primaryName: answer.primary.name)
            do {
                try store.save(paired)
            } catch {
                return refuse(WatchPairingCopy.cantReachNostromo)
            }
            credential = paired
            state = .paired(primaryName: paired.primaryName)
        case 410: refuse(WatchPairingCopy.expired)
        case 400: refuse(WatchPairingCopy.wrongCode)
        case 429: refuse(WatchPairingCopy.tooManyTries)
        default:  refuse(WatchPairingCopy.cantReachNostromo)
        }
    }

    private func refuse(_ line: String) {
        message = line
        state = .notPaired
    }
}
