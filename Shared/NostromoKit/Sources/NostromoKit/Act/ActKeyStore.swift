#if !os(tvOS)
// Not compiled for tvOS: the Apple TV is read-only (no Secure Enclave key, no push, no state-changing sender).
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
// NostromoKit — ActKeyStore.swift
//
// The device's Act key: a P-256 key made at grant step 2 in the Secure Enclave, which signs every
// Act action. The private key never leaves the enclave; what the app holds is an opaque blob
// (`dataRepresentation`) only this device's enclave can use, kept in the Keychain
// (`com.hammer.nostromo.act-key`, this device only, data-protection keychain).
//
// Everything Secure-Enclave-specific sits behind `ActKeyStore` and `ActSigner`, so the Act session,
// the grant and the send states are tested with a software key (`SoftwareActKeyStore`). The
// enclave itself is absent from the simulator and CI.
//
// The Act session is an evaluated `LAContext` (`ActSession`): the key is loaded with it, so a
// signature needs no further prompt while it lives, and ending the session invalidates it.
// `ActKeyPolicy` is the one switch between the two designs: `.biometryBound` (the enclave itself
// asks for the user's presence unless the context was evaluated) and `.appGated` (the key is plain
// `.privateKeyUsage`; the app gates it with the same context). The choice is made on a real device.

import Foundation
import CryptoKit
import LocalAuthentication
import Security

/// How the key is protected.
public enum ActKeyPolicy: Equatable {
    /// `[.privateKeyUsage, .userPresence]`: the enclave requires Face ID or the passcode to sign.
    case biometryBound
    /// `[.privateKeyUsage]`: the enclave signs for this app; the app gates it with the Act session.
    case appGated

    /// The Security framework's access-control flags for a key made with this policy.
    public var accessFlags: SecAccessControlCreateFlags {
        switch self {
        case .biometryBound: return [.privateKeyUsage, .userPresence]
        case .appGated:      return [.privateKeyUsage]
        }
    }

    /// The policy this build makes keys with. The one line to change if the real device decides
    /// that a reused `LAContext` does not stop the enclave asking again.
    public static let current: ActKeyPolicy = .biometryBound
}

/// Signs Act actions. The enclave's private key is behind this; the app sees only the public point.
public protocol ActSigner {
    /// The X9.63 uncompressed point: 65 bytes starting `0x04`.
    var publicKeyX963: Data { get }
    /// ECDSA P-256 over SHA-256(`bytes`), DER encoded.
    func sign(_ bytes: Data) throws -> Data
}

public protocol ActKeyStore {
    /// Makes a new key (replacing any old one), bound to `context` for use.
    func create(policy: ActKeyPolicy, context: LAContext) throws -> ActSigner
    /// The key, usable with `context`; nil when there is none (and only then). Reading the public
    /// point asks for nothing; a signature asks unless `context` was evaluated. A key that exists
    /// but cannot be read now (the phone is locked: `errSecInteractionNotAllowed`; any other
    /// status) THROWS: "no key" and "cannot read it now" are different answers.
    func load(context: LAContext) throws -> ActSigner?
    /// Deletes the key and what refers to it. Not an error when there is none.
    func delete() throws
}

public enum ActKeyError: Error, Equatable {
    case secureEnclaveUnavailable
    case keychain(OSStatus)
    case accessControl
}

// MARK: - Secure Enclave

/// The production store: a CryptoKit Secure Enclave key whose blob is a Keychain item.
public final class SecureEnclaveActKeyStore: ActKeyStore {
    public static let service = "com.hammer.nostromo.act-key"
    public static let account = "act-key"

    /// Where the blob is kept: this device only, only while a passcode is set (the enclave key has
    /// the same condition), in the data-protection keychain.
    public static let blobAccessibility = kSecAttrAccessibleWhenPasscodeSetThisDeviceOnly

    private let service: String
    private let account: String

    /// `service` and `account` are overridable only so a test can use a throwaway item.
    public init(service: String = SecureEnclaveActKeyStore.service,
                account: String = SecureEnclaveActKeyStore.account) {
        self.service = service
        self.account = account
    }

    public func create(policy: ActKeyPolicy, context: LAContext) throws -> ActSigner {
        guard SecureEnclave.isAvailable else { throw ActKeyError.secureEnclaveUnavailable }
        try delete()
        var error: Unmanaged<CFError>?
        guard let access = SecAccessControlCreateWithFlags(
            nil, Self.blobAccessibility, policy.accessFlags, &error) else {
            throw ActKeyError.accessControl
        }
        let key = try SecureEnclave.P256.Signing.PrivateKey(
            compactRepresentable: false, accessControl: access, authenticationContext: context)
        try store(key.dataRepresentation)
        return EnclaveSigner(key: key)
    }

    public func load(context: LAContext) throws -> ActSigner? {
        guard let blob = try readBlob() else { return nil }
        let key = try SecureEnclave.P256.Signing.PrivateKey(
            dataRepresentation: blob, authenticationContext: context)
        return EnclaveSigner(key: key)
    }

    public func delete() throws {
        let status = SecItemDelete(baseQuery() as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else {
            throw ActKeyError.keychain(status)
        }
    }

    private struct EnclaveSigner: ActSigner {
        let key: SecureEnclave.P256.Signing.PrivateKey
        var publicKeyX963: Data { key.publicKey.x963Representation }
        func sign(_ bytes: Data) throws -> Data { try key.signature(for: bytes).derRepresentation }
    }

    private func store(_ blob: Data) throws {
        var add = baseQuery()
        add[kSecValueData as String] = blob
        add[kSecAttrAccessible as String] = Self.blobAccessibility
        let status = SecItemAdd(add as CFDictionary, nil)
        guard status == errSecSuccess else { throw ActKeyError.keychain(status) }
    }

    private func readBlob() throws -> Data? {
        var query = baseQuery()
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var out: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &out)
        if status == errSecItemNotFound { return nil }
        guard status == errSecSuccess, let data = out as? Data else { throw ActKeyError.keychain(status) }
        return data
    }

    private func baseQuery() -> [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
            kSecUseDataProtectionKeychain as String: true,
        ]
    }
}

// MARK: - Software (tests)

#if DEBUG

/// A software P-256 key in memory, standing in for the enclave. It records how it was made so a
/// test can see the policy and the context the grant used.
public final class SoftwareActKeyStore: ActKeyStore {
    private var key: P256.Signing.PrivateKey?
    /// The policy the current key was made with, nil when there is none.
    public private(set) var createdPolicy: ActKeyPolicy?
    public private(set) var createCount = 0
    public private(set) var deleteCount = 0
    /// Set to make the next `create` fail.
    public var failNextCreate = false
    /// Set to make `load` throw, as a locked phone's Keychain does; the key is still there.
    public var failLoad = false
    /// Set to make every `load` throw this (a blob CryptoKit will not load, a decode error, ...).
    public var loadError: Error?
    /// Errors the next loads throw, one each, then loads succeed again.
    public var queuedLoadErrors: [Error] = []

    public init(key: P256.Signing.PrivateKey? = nil) { self.key = key }

    public var hasKey: Bool { key != nil }

    public func create(policy: ActKeyPolicy, context: LAContext) throws -> ActSigner {
        if failNextCreate {
            failNextCreate = false
            throw ActKeyError.secureEnclaveUnavailable
        }
        let fresh = P256.Signing.PrivateKey()
        key = fresh
        createdPolicy = policy
        createCount += 1
        return SoftwareSigner(key: fresh)
    }

    public func load(context: LAContext) throws -> ActSigner? {
        if failLoad { throw ActKeyError.keychain(errSecInteractionNotAllowed) }
        if !queuedLoadErrors.isEmpty { throw queuedLoadErrors.removeFirst() }
        if let loadError { throw loadError }
        return key.map { SoftwareSigner(key: $0) }
    }

    public func delete() throws {
        key = nil
        createdPolicy = nil
        deleteCount += 1
    }

    private struct SoftwareSigner: ActSigner {
        let key: P256.Signing.PrivateKey
        var publicKeyX963: Data { key.publicKey.x963Representation }
        func sign(_ bytes: Data) throws -> Data { try key.signature(for: bytes).derRepresentation }
    }
}
#endif
#endif
