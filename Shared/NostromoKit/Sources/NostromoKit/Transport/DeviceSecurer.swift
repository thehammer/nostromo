// NostromoKit — DeviceSecurer.swift
//
// "Secure this iPhone" (T3): pins an existing pairing and replaces its token, which was minted and
// sent in cleartext, with one minted over TLS. Never automatic: it runs only with a pairing code the
// operator brought up on a secured Mac or on the primary (`docs/device-tls.md`, "Token rotation").
//
//   1. no code, no rotation; with an Act grant, the Act key signs `ActProof.rotateBytes` first (one
//      Face ID prompt): a cancelled prompt sends nothing
//   2. a one-shot `wss://` socket pinned to `pin`, with the credential's CURRENT token: Hello, the
//      Welcome, the one-shot Subscribe, then `device_rotate_token { request_id, code, proof? }`. The
//      code goes out only here, on the pinned connection, never on a pairing socket and never with
//      `Pair`. The pin is NOT saved at the Welcome: until the server accepts the code it is only this
//      connection's candidate (a hostile QR and a made-up code must not leave the phone pinned to the
//      attacker's key).
//   3. `device_token_rotated` → ONE Keychain write {token: new, previousToken: old, serverPin,
//      tokenSecured: false}: the only place the pin is saved. If the write fails the old token is kept
//      (the primary drops an unused pending token after 24 h). The client then reconnects with the new
//      token; its first Welcome marks it secured and forgets the old one
//      (`WebSocketClient.settleRotation`).
//   4. `device_admin_error`, `Unauthorized`, a dropped connection, a timeout or a cancelled Face ID
//      prompt → the credential is byte-for-byte unchanged. `token_not_current` is tried once more,
//      silently, on a fresh connection.
//
// Residual risk (a device without Act, so no proof): an attacker who relays a LIVE code to the real
// server could rotate onto its own pinned socket. With Act the proof is signed over this connection's
// pin, so a relayed rotation is refused `bad_proof`.
//
// The token and the code never reach a log, a description or a published property.

import Foundation
import os

private let log = Logger(subsystem: "com.hammer.nostromo.ios", category: "DeviceSecurer")

/// Signs the rotation bytes with this device's Act key (one Face ID prompt). nil: the operator
/// cancelled, or the key cannot be used; nothing is sent.
public protocol RotationSigner {
    @MainActor func sign(_ bytes: Data) async -> Data?
}

/// How securing ended.
public enum SecureOutcome: Equatable, Sendable {
    /// The new token is saved; the next connection with it secures the device.
    case rotated
    /// The primary refused; the credential is unchanged.
    case refused(DeviceAdminRefusal)
    /// The server at the address showed another key. Nothing was sent.
    case serverKeyChanged(seen: String)
    /// Could not reach the server, or it did not answer in time.
    case unreachable
    /// The Keychain refused the new token; the old one is kept.
    case notSaved
    /// The Face ID prompt was cancelled or failed; nothing was sent.
    case signingCancelled
    /// There is no pairing to secure, or no code.
    case nothingToSecure
    /// The primary answered `Unauthorized` to the current token.
    case unauthorized
}

/// Secures this device's pairing. `DeviceSecurer` is the real one.
@MainActor
public protocol DeviceSecuring: AnyObject {
    /// `act`: this device's Act signer when it holds an Act grant (the proof is then required), nil
    /// for a View-only device (no proof is sent).
    func secure(pin: ServerPin, code: String, act: RotationSigner?) async -> SecureOutcome
}

@MainActor
public final class DeviceSecurer: DeviceSecuring {
    public let host: String
    public let port: UInt16
    private let credentials: DeviceCredentialStore
    private let timeout: TimeInterval
    var makeChannel: DeviceChannelFactory = WebSocketChannel.make
    var makeRequestId: () -> String = { UUID().uuidString.lowercased() }

    public init(host: String, port: UInt16, credentials: DeviceCredentialStore, timeout: TimeInterval = 10) {
        self.host = host
        self.port = port
        self.credentials = credentials
        self.timeout = timeout
    }

    public func secure(pin: ServerPin, code: String, act: RotationSigner?) async -> SecureOutcome {
        guard let credential = credentials.load(), PairLink.isValidCode(code) else { return .nothingToSecure }
        let requestId = makeRequestId()
        var proof: String?
        if let act {
            guard let bytes = try? ActProof.rotateBytes(deviceId: credential.deviceId, requestId: requestId, serverPin: pin),
                  let signature = await act.sign(bytes) else { return .signingCancelled }
            proof = ActProof.base64url(signature)
        }
        let request = ClientDeviceRotateToken(requestId: requestId, code: code, proof: proof)
        var outcome = await attempt(request, pin: pin)
        if outcome == .refused(.tokenNotCurrent) {
            outcome = await attempt(request, pin: pin)
        }
        log.info("securing ended: \(String(describing: outcome), privacy: .public)")
        return outcome
    }

    /// One pinned connection with the credential as it is now.
    private func attempt(_ request: ClientDeviceRotateToken, pin: ServerPin) async -> SecureOutcome {
        guard let credential = credentials.load() else { return .nothingToSecure }
        guard let channel = try? makeChannel(host, port, credential.token, pin) else { return .unreachable }
        defer { channel.cancel() }
        channel.resume()
        let credentials = self.credentials
        do {
            return try await withDeadline(timeout) { @MainActor in
                let encoder = JSONEncoder()
                try await channel.send(try encoder.encode(ClientHello(clientId: UUID().uuidString, protocolVersion: 4)))
                var requested = false
                while true {
                    switch ServerMsg.decode(from: try await channel.receive()) {
                    case .welcome where !requested:
                        requested = true
                        // The pin is not saved here: only with the rotated token, below.
                        try await channel.send(try encoder.encode(ClientSubscribe.oneShot))
                        try await channel.send(try encoder.encode(request))
                    case .deviceTokenRotated(let requestId, let token) where requestId == request.requestId:
                        let rotated = credential.with(token: token.value, serverPin: .some(pin), tokenSecured: false,
                                                      previousToken: .some(credential.token))
                        do { try credentials.save(rotated) } catch { return .notSaved }
                        return .rotated
                    case .deviceAdminError(let requestId, let reason) where requestId == request.requestId:
                        return .refused(reason)
                    case .unauthorized:
                        return .unauthorized
                    default:
                        continue
                    }
                }
            }
        } catch {
            if error is TimeoutError { return .unreachable }
            switch channel.failure(for: error) {
            case .serverKeyChanged(let seen): return .serverKeyChanged(seen: seen)
            case .unauthorizedFrame, .closed(code: ConnectionFailure.unauthorizedCloseCode): return .unauthorized
            case .tlsRequired: return .refused(.tlsRequired)
            default: return .unreachable
            }
        }
    }
}
