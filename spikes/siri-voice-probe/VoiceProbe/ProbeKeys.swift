// The three test keys. All are Secure Enclave P-256 keys whose blobs are this app's own Keychain items.

import CryptoKit
import Foundation
import LocalAuthentication
import Security

enum ProbeKey: String, CaseIterable {
    /// Like Nostromo's key today.
    case a = "A"
    /// The same Face ID rule, readable while locked.
    case b = "B"
    /// A separate, limited hands-free key.
    case c = "C"

    var accessibility: CFString {
        switch self {
        case .a: return kSecAttrAccessibleWhenPasscodeSetThisDeviceOnly
        case .b, .c: return kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        }
    }

    var flags: SecAccessControlCreateFlags {
        switch self {
        case .a, .b: return [.privateKeyUsage, .userPresence]
        case .c: return [.privateKeyUsage]
        }
    }
}

enum ProbeKeys {
    /// The only bytes this app ever signs.
    static let testMessage = Data("voice-probe test, not an action".utf8)

    private static let service = "com.hammer.nostromo.voiceprobe.testkeys"

    /// A context that can never put up a prompt.
    static func silentContext() -> LAContext {
        let context = LAContext()
        context.interactionNotAllowed = true
        return context
    }

    /// Makes all three keys, replacing any old ones. Call only after `context` passed Face ID.
    static func makeAll(context: LAContext) throws {
        try deleteAll()
        guard SecureEnclave.isAvailable else { throw ProbeError.noSecureEnclave }
        for key in ProbeKey.allCases {
            var error: Unmanaged<CFError>?
            guard let access = SecAccessControlCreateWithFlags(nil, key.accessibility, key.flags, &error) else {
                if let error { throw error.takeRetainedValue() }
                throw ProbeError.accessControl
            }
            let made = try SecureEnclave.P256.Signing.PrivateKey(
                compactRepresentable: false, accessControl: access, authenticationContext: context)
            var item = query(key)
            item[kSecValueData as String] = made.dataRepresentation
            item[kSecAttrAccessible as String] = key.accessibility
            try check(SecItemAdd(item as CFDictionary, nil))
        }
    }

    /// Signs the test message, checks the signature against the public key and throws it away.
    static func signTest(_ key: ProbeKey, context: LAContext) throws {
        var read = query(key)
        read[kSecReturnData as String] = true
        read[kSecMatchLimit as String] = kSecMatchLimitOne
        var out: CFTypeRef?
        try check(SecItemCopyMatching(read as CFDictionary, &out))
        guard let blob = out as? Data else { throw ProbeError.unreadableItem }
        let loaded = try SecureEnclave.P256.Signing.PrivateKey(
            dataRepresentation: blob, authenticationContext: context)
        let signature = try loaded.signature(for: ProbeKeys.testMessage)
        guard loaded.publicKey.isValidSignature(signature, for: ProbeKeys.testMessage) else {
            throw ProbeError.badSignature
        }
    }

    /// Removes all three. Tries each even if one fails.
    static func deleteAll() throws {
        var failure: OSStatus?
        for key in ProbeKey.allCases {
            let status = SecItemDelete(query(key) as CFDictionary)
            if status != errSecSuccess && status != errSecItemNotFound { failure = status }
        }
        if let failure { try check(failure) }
    }

    private static func check(_ status: OSStatus) throws {
        guard status == errSecSuccess else {
            throw NSError(domain: NSOSStatusErrorDomain, code: Int(status))
        }
    }

    private static func query(_ key: ProbeKey) -> [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: "key-\(key.rawValue)",
            kSecUseDataProtectionKeychain as String: true,
        ]
    }
}

enum ProbeError: Int, Error {
    case noSecureEnclave = 1
    case accessControl = 2
    case unreadableItem = 3
    case badSignature = 4
}

/// The exact domain and code of an error, and of the error under it. No message text.
func describeError(_ error: Error) -> String {
    let outer = error as NSError
    var text = "\(outer.domain) \(outer.code)"
    if let inner = outer.userInfo[NSUnderlyingErrorKey] as? NSError {
        text += " (under: \(inner.domain) \(inner.code))"
    }
    // CryptoKit keeps its underlying status in the case itself.
    if let crypto = error as? CryptoKitError {
        text += " [\(crypto)]"
    }
    return text
}
