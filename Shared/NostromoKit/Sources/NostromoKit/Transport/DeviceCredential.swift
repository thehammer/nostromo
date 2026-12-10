// NostromoKit — DeviceCredential.swift
//
// The phone's pairing: the token the server gave it and what it needs to show and use it. The token
// lives only in the Keychain (`…ThisDeviceOnly`, so it never reaches a backup or another device) and
// is never written to UserDefaults, the content cache, a log or a view (W11-5). The item is NOT keyed
// by address, so changing the server address keeps the pairing (PRD-AC33). One item holds the token,
// the pin and the rotation state, so each change is one atomic write; the notification extension
// reads it fresh for every push.

import CryptoKit
import Foundation
import Security

public struct DeviceCredential: Codable, Equatable, Sendable, CustomStringConvertible, CustomDebugStringConvertible,
                                CustomReflectable {
    public let token: String
    public let deviceId: String
    public let serverId: String
    public let name: String
    /// The primary's TLS key (T3). Set: this credential is only ever used on `wss://` with this pin.
    /// nil: a pairing from before TLS, still on `ws://` until it is secured.
    public let serverPin: ServerPin?
    /// The token was minted over TLS (a pinned pairing, or a rotation whose new token has worked).
    public let tokenSecured: Bool
    /// The token a rotation replaced, kept only until the first connection with the new one succeeds
    /// (the primary drops an unused pending token after 24 h). Never presented once the new one
    /// worked; never used by the notification extension.
    public let previousToken: String?

    public init(token: String, deviceId: String, serverId: String, name: String,
                serverPin: ServerPin? = nil, tokenSecured: Bool = false, previousToken: String? = nil) {
        self.token = token
        self.deviceId = deviceId
        self.serverId = serverId
        self.name = name
        self.serverPin = serverPin
        self.tokenSecured = tokenSecured
        self.previousToken = previousToken
    }

    /// Secure: pinned, and its token was minted over TLS.
    public var isSecure: Bool { serverPin != nil && tokenSecured }

    /// A copy with some fields replaced (the identity, the name and the server stay).
    public func with(token: String? = nil, serverPin: ServerPin?? = nil, tokenSecured: Bool? = nil,
                     previousToken: String?? = nil) -> DeviceCredential {
        DeviceCredential(token: token ?? self.token, deviceId: deviceId, serverId: serverId, name: name,
                         serverPin: serverPin ?? self.serverPin, tokenSecured: tokenSecured ?? self.tokenSecured,
                         previousToken: previousToken ?? self.previousToken)
    }

    // MARK: - Codable: an item written before T3 has no pin, is not secured and has no previous token.

    enum CodingKeys: String, CodingKey {
        case token, deviceId, serverId, name, serverPin, tokenSecured, previousToken
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        token = try c.decode(String.self, forKey: .token)
        deviceId = try c.decode(String.self, forKey: .deviceId)
        serverId = try c.decode(String.self, forKey: .serverId)
        name = try c.decode(String.self, forKey: .name)
        serverPin = try c.decodeIfPresent(ServerPin.self, forKey: .serverPin)
        tokenSecured = try c.decodeIfPresent(Bool.self, forKey: .tokenSecured) ?? false
        previousToken = try c.decodeIfPresent(String.self, forKey: .previousToken)
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(token, forKey: .token)
        try c.encode(deviceId, forKey: .deviceId)
        try c.encode(serverId, forKey: .serverId)
        try c.encode(name, forKey: .name)
        try c.encodeIfPresent(serverPin, forKey: .serverPin)
        try c.encode(tokenSecured, forKey: .tokenSecured)
        try c.encodeIfPresent(previousToken, forKey: .previousToken)
    }

    // Never prints a token (current or previous).
    public var description: String {
        "DeviceCredential(device: \(deviceId), name: \(name), token: <redacted>, "
            + "pin: \(serverPin?.fingerprint ?? "none"), secured: \(tokenSecured), "
            + "previous: \(previousToken == nil ? "none" : "<redacted>"))"
    }
    public var debugDescription: String { description }
    public var customMirror: Mirror {
        Mirror(self, children: ["deviceId": deviceId, "serverId": serverId, "name": name,
                                "serverPin": serverPin as Any, "tokenSecured": tokenSecured])
    }
}

/// Where the credential lives. The app uses the Keychain; tests inject the in-memory store.
public protocol DeviceCredentialStore: AnyObject {
    func load() -> DeviceCredential?
    func save(_ credential: DeviceCredential) throws
    func clear() throws
    /// Records, in its own small item, that a rotation's new token has worked, so `token` (the
    /// rotation's previous one) is never presented again, even if the credential still names it
    /// because writing the credential failed. Written BEFORE the credential (`WebSocketClient`).
    func retire(token: String) throws
    /// `token` was retired by `retire(token:)`.
    func isRetired(token: String) -> Bool
}

extension DeviceCredentialStore {
    /// SHA-256 of a retired token, hex: the marker never holds the token itself.
    static func retiredMarker(_ token: String) -> String {
        SHA256.hash(data: Data(token.utf8)).map { String(format: "%02x", $0) }.joined()
    }
}

extension DeviceCredentialStore {
    /// What the app resumes with at launch: the credential and the address it was paired at. A
    /// credential with no saved address is an orphan (Keychain items outlive an app delete, the
    /// saved address does not): there is no server it may be sent to, so it is deleted here rather
    /// than kept for a pairing link to ask for.
    public func resumeOrDiscardOrphan(address: String?) -> (credential: DeviceCredential, address: String)? {
        guard let credential = load() else { return nil }
        guard let address, !address.isEmpty else {
            try? clear()
            return nil
        }
        return (credential, address)
    }
}

public struct DeviceCredentialError: Error, Equatable {
    public let status: OSStatus
}

/// The Keychain store: one generic-password item, a fixed service and account.
public final class KeychainDeviceCredentialStore: DeviceCredentialStore {
    public static let service = "com.hammer.nostromo.device"
    public static let account = "device-credential"

    private let service: String
    private let account: String
    private let accessGroup: String?

    /// `service` and `account` are overridable only so a test can use a throwaway item.
    public init(service: String = KeychainDeviceCredentialStore.service,
                account: String = KeychainDeviceCredentialStore.account,
                accessGroup: String? = nil) {
        self.service = service
        self.account = account
        self.accessGroup = accessGroup
    }

    public func load() -> DeviceCredential? {
        var query = baseQuery()
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var out: CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary, &out) == errSecSuccess,
              let data = out as? Data else { return nil }
        return try? JSONDecoder().decode(DeviceCredential.self, from: data)
    }

    public func save(_ credential: DeviceCredential) throws {
        let data = try JSONEncoder().encode(credential)
        let update = [kSecValueData as String: data]
        var status = SecItemUpdate(baseQuery() as CFDictionary, update as CFDictionary)
        if status == errSecItemNotFound {
            var add = baseQuery()
            add[kSecValueData as String] = data
            add[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
            status = SecItemAdd(add as CFDictionary, nil)
        }
        guard status == errSecSuccess else { throw DeviceCredentialError(status: status) }
    }

    public func clear() throws {
        let status = SecItemDelete(baseQuery() as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else {
            throw DeviceCredentialError(status: status)
        }
    }

    public func retire(token: String) throws {
        let data = Data(Self.retiredMarker(token).utf8)
        let query = baseQuery(account: retiredAccount)
        var status = SecItemUpdate(query as CFDictionary, [kSecValueData as String: data] as CFDictionary)
        if status == errSecItemNotFound {
            var add = query
            add[kSecValueData as String] = data
            add[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
            status = SecItemAdd(add as CFDictionary, nil)
        }
        guard status == errSecSuccess else { throw DeviceCredentialError(status: status) }
    }

    public func isRetired(token: String) -> Bool {
        var query = baseQuery(account: retiredAccount)
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var out: CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary, &out) == errSecSuccess,
              let data = out as? Data else { return false }
        return String(decoding: data, as: UTF8.self) == Self.retiredMarker(token)
    }

    /// The retired-token marker's item (`retire(token:)`): a hash, never a token.
    private var retiredAccount: String { account + "-retired" }

    private func baseQuery(account: String? = nil) -> [String: Any] {
        var query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account ?? self.account,
            kSecUseDataProtectionKeychain as String: true,
        ]
        if let accessGroup { query[kSecAttrAccessGroup as String] = accessGroup }
        return query
    }
}

/// An in-memory store for tests and previews.
public final class InMemoryDeviceCredentialStore: DeviceCredentialStore {
    private var credential: DeviceCredential?

    public init(_ credential: DeviceCredential? = nil) { self.credential = credential }

    private var retired: Set<String> = []

    public func load() -> DeviceCredential? { credential }
    public func save(_ credential: DeviceCredential) throws { self.credential = credential }
    public func clear() throws { credential = nil }
    public func retire(token: String) throws { retired.insert(Self.retiredMarker(token)) }
    public func isRetired(token: String) -> Bool { retired.contains(Self.retiredMarker(token)) }
}
