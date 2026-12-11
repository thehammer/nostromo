// NostromoKit — PairingFlowModel.swift
//
// The pairing flow as a state machine, so the rules the PRD and Ada's sign-offs pin down are tested
// in Kit rather than only seen in views:
//
//   D4  `PairCheck` runs first. Expired, wrong and can't-reach show before the confirmation step, and
//       the check never uses up the code. A refusal on **Pair** after a good check shows the matching
//       failure and keeps the name the operator edited.
//   D6  With a stored credential the phone proves it knows this server (an HMAC over the server's
//       challenge, never the token) on the SAME socket it later pairs on:
//         knows_device == true   -> the replace line; stop the old client; Pair { replace: true }
//         false or no answer     -> the warning line; wipe content; stop the old client;
//                                   Pair { replace: false }; then ask the old server to forget us
//         no credential          -> a fresh pairing, no proof sent
//       If Pair fails, the old credential stays and the old client is restarted.
//   D1  A Local Network refusal is its own failure and never uses up the code.
//
// TLS (T3):
//   T-D5  New pairings are TLS only. A QR whose link has `fp` pairs on a `wss://` socket pinned to it;
//         a link without `fp` is refused and nothing is sent.
//   T-D4  Typed pairing reads the server's key first (`ServerKeyProbe`, nothing else is sent), shows
//         its fingerprint, and only after "It matches" asks for the code; `PairCheck` then goes out
//         pinned to that key. "It doesn't match" sends nothing.
//   Secure mode: a scanned QR (with `fp`) on a device whose pairing is not secure yet offers "Secure
//         this iPhone's connection" instead of a re-pair: the device keeps its name, Act grant and
//         acceptances; the code goes out only in `device_rotate_token` on the pinned connection
//         (`DeviceSecurer`), never on a pairing socket and never with `Pair`. Settings ▸ Compare server
//         key is the typed form of the same thing.
//   One key rule for every entry (`ServerKeyRule`), decided on the KEY: when a pin is saved, a
//         scanned, linked or typed code that meets another key at the saved host fails as "server key
//         changed" and nothing is sent; at any other host it is a different server (no proof, never
//         "same server", the different-server confirmation names both keys). Only Settings ▸ Secure
//         this iPhone / Compare server key, by hand, replaces a saved key at the saved host.
//   The D6 proof goes only to a key this device has verified: its saved pin; or, for a pinless
//         pairing, a key from the in-app scanner, Settings or a typed fingerprint compare at the saved
//         host AND port, never a key that only a `nostromo://` link named. A pinless pairing's token
//         (Secure this iPhone) likewise goes only to the saved host and port; another port on the
//         saved host is a different server.

import Foundation

public enum PairingFailure: Equatable {
    case expired
    case invalid
    case unreachable
    case localNetworkDenied
    /// The server paired us but the Keychain refused the token.
    case notSaved
    /// The address is not one the phone can open a socket to (a malformed host).
    case badAddress
    /// A pairing link without `fp`: it cannot set up a secure connection. Nothing was sent.
    case linkNotSecure
    /// The server does not offer TLS yet. Nothing was sent.
    case noTLS
    /// The server's key is not the one this pairing pinned (`seen`: its fingerprint).
    case serverKeyChanged(seen: String)
    /// Securing was refused by the primary; the pairing is unchanged.
    case securingRefused(DeviceAdminRefusal)
    /// The Face ID prompt for securing was cancelled; nothing was sent.
    case signingCancelled
}

/// Why the key is being checked: to pair, or to secure an existing pairing.
public enum KeyCheckPurpose: Equatable {
    case pair
    case secure
}

/// A server key a person is asked to compare (typed pairing, Compare server key).
public struct KeyCheck: Equatable {
    public let address: String
    public let port: UInt16
    public let pin: ServerPin
    public let purpose: KeyCheckPurpose
    /// Securing: the fingerprint of the different key this device pinned before (the server's key was
    /// changed, or this is not the same server). nil when there was none, or it is the same key.
    public var replacesKey: String? = nil
    /// What the person compares: `4F2A 91C3 7B10 E5D2`.
    public var fingerprint: String { pin.fingerprint }
}

/// "Secure this iPhone's connection", offered for a scanned code (or a typed one after a key check).
public struct SecureOffer: Equatable {
    public let address: String
    public let port: UInt16
    public let pin: ServerPin
    public let code: String
    /// The fingerprint of the different key this device pinned before; only from Settings ▸ Secure this
    /// iPhone (an explicit re-secure after the server key changed).
    public var replacesKey: String? = nil
}

/// What pairing will do to the pairing this device already has.
public enum PairingReplacement: Equatable {
    case none
    /// The server proved it knows this device: the new pairing replaces the old one.
    case sameServer
    /// Anything else: the old server is left behind and the device's content is removed.
    case differentServer(oldAddress: String, oldPort: UInt16)
    /// A key is saved but the address is not (a reinstall: the Keychain survives, UserDefaults does
    /// not). Same consequences as `differentServer`; no proof or token is ever sent.
    case differentServerNoAddress
}

public struct PairingConfirmation: Equatable {
    public let address: String
    public let port: UInt16
    public let code: String
    public let offer: PairOffer
    public let existing: PairingReplacement
    /// The key the pairing socket was pinned to; the new credential keeps it.
    public let pin: ServerPin
    /// The fingerprint of the key this device has pinned now, when it is not `pin` (another server).
    public let previousKey: String?
    /// How the code arrived (the confirmation says "scanned", "opened" or "typed").
    public let entry: KeyEntry

    public init(address: String, port: UInt16, code: String, offer: PairOffer, existing: PairingReplacement,
                pin: ServerPin, previousKey: String? = nil, entry: KeyEntry = .scan) {
        self.entry = entry
        self.address = address
        self.port = port
        self.code = code
        self.offer = offer
        self.existing = existing
        self.pin = pin
        self.previousKey = previousKey
    }
}

public enum PairingStep: Equatable {
    case idle
    /// Reading the server's key (typed pairing, Compare server key). Nothing else is sent.
    case probing(address: String)
    /// Showing the key's fingerprint: It matches / It doesn't match.
    case checkingKey(KeyCheck)
    /// The key matched: the code field.
    case enteringCode(KeyCheck)
    /// "It doesn't match": don't pair. Nothing was sent.
    case keyRejected
    /// A scanned code on a device that is not secure yet: Secure this iPhone's connection.
    case offeringSecure(SecureOffer)
    /// Securing the existing pairing.
    case securing
    /// The new token is saved; the connection secures itself on its next Welcome.
    case secured
    case checking
    case confirming(PairingConfirmation)
    case pairing(PairingConfirmation)
    case succeeded(name: String)
    /// `confirmation` is set when the check had passed (the operator's name is kept for a retry).
    case failed(PairingFailure, address: String, confirmation: PairingConfirmation?)
}

/// The socket the flow talks to; `PairingClient` is the real one.
@MainActor
public protocol PairingServer: AnyObject {
    var isOpen: Bool { get }
    func check(code: String, proof: String?) async throws -> PairOffer
    func pair(code: String, name: String, kind: DeviceKindWire, replace: Bool) async throws -> PairedResult
    func close()
}

extension PairingClient: PairingServer {}

/// What the app does around a pairing: the clients and content it owns.
@MainActor
public protocol PairingSideEffects: AnyObject {
    /// The address the paired client is using now, if any.
    var currentServer: (address: String, port: UInt16)? { get }
    func stopCurrentClient()
    func restartCurrentClient()
    /// `DaemonStore.wipeAll()`.
    func wipeContent()
    /// Opens a short authenticated socket to the old server with the old credential and sends
    /// `DeviceUnpairSelf` (5 s budget). Unreachable is fine: the old entry goes stale.
    func unpairFromOldServer(address: String, port: UInt16, credential: DeviceCredential) async
    /// The new pairing is saved: build the client for it.
    func didPair(_ credential: DeviceCredential, address: String, port: UInt16)
    /// This device's Act signer when it holds an Act grant; nil for a View-only device.
    var rotationSigner: RotationSigner? { get }
    /// The existing pairing was secured at `address` (the credential is already saved): restart the
    /// client on it.
    func didSecure(address: String, port: UInt16)
}

extension PairingSideEffects {
    public var rotationSigner: RotationSigner? { nil }
    public func didSecure(address: String, port: UInt16) { restartCurrentClient() }
}

@MainActor
public final class PairingFlowModel: ObservableObject {

    @Published public private(set) var step: PairingStep = .idle
    /// The Name field; pre-filled from the offer, then the operator's. Kept across a failure.
    @Published public var name: String = ""

    public let kind: DeviceKindWire
    private let credentials: DeviceCredentialStore
    private let makeServer: (String, UInt16, ServerPin) -> PairingServer
    private let makeSecurer: (String, UInt16) -> DeviceSecuring
    private let probe: ServerKeyProbing
    private let effects: PairingSideEffects

    private var server: PairingServer?
    private var oldCredential: DeviceCredential?

    /// `makeServer` opens a pairing socket pinned to the given key; there is no plaintext pairing.
    public init(kind: DeviceKindWire, credentials: DeviceCredentialStore,
                effects: PairingSideEffects,
                probe: ServerKeyProbing = ServerKeyProbe(),
                makeSecurer: ((String, UInt16) -> DeviceSecuring)? = nil,
                makeServer: @escaping (String, UInt16, ServerPin) -> PairingServer) {
        self.kind = kind
        self.credentials = credentials
        self.effects = effects
        self.probe = probe
        self.makeServer = makeServer
        self.makeSecurer = makeSecurer ?? { address, port in
            DeviceSecurer(host: address, port: port, credentials: credentials)
        }
    }

    /// "iPhone" or "iPad".
    public var kindName: String { kind == .ipad ? "iPad" : "iPhone" }

    // MARK: - Scanned codes

    /// A scanned (or system-Camera) pairing link. Without `fp` it is refused and nothing is sent. A key
    /// other than the one saved for this host is a changed key and nothing is sent, unless `entry` is
    /// Settings' explicit replace (`ServerKeyRule`). On a device whose pairing is not secure yet (or
    /// from Settings ▸ Secure this iPhone: always) it offers to secure it; otherwise it pairs over TLS
    /// pinned to `fp`.
    public func begin(link: PairLink, entry: KeyEntry = .link) async {
        guard let pin = link.serverPin else {
            step = .failed(.linkNotSecure, address: link.host, confirmation: nil)
            return
        }
        let current = effects.currentServer
        let credential = credentials.load()
        var replaced: ServerPin?
        switch ServerKeyRule.verdict(credential: credential, savedHost: current?.address, host: link.host,
                                     offered: pin, entry: entry) {
        case .serverKeyChanged(let seen):
            step = .failed(.serverKeyChanged(seen: seen), address: link.host, confirmation: nil)
            return
        case .replace(let old):
            replaced = old
        case .proceed, .noKey, .differentServer:
            break
        }
        // The token goes to a key this phone has not verified only at the host AND port it already talks
        // to (an on-path attacker could answer there, and the token already crosses that path in clear;
        // another port on the same host could be another account's process). Anywhere else the code is
        // a pairing: the different-server confirmation, no proof, no token.
        if let current, let credential, entry == .settingsReplace || !credential.isSecure,
           ServerKeyRule.sameHost(current.address, link.host), current.port == link.port {
            step = .offeringSecure(SecureOffer(address: link.host, port: link.port, pin: pin, code: link.code,
                                               replacesKey: replaced?.fingerprint))
            return
        }
        await begin(address: link.host, port: link.port, code: link.code, pin: pin, entry: entry)
    }

    // MARK: - Typed codes: the key first

    /// Typed pairing (`.pair`) or Compare server key (`.secure`): reads the server's key and shows its
    /// fingerprint. Nothing but the TLS handshake goes to the server.
    public func checkKey(address: String, port: UInt16, purpose: KeyCheckPurpose) async {
        server?.close()
        server = nil
        step = .probing(address: address)
        switch await probe.probe(host: address, port: port) {
        case .success(let pin):
            var check = KeyCheck(address: address, port: port, pin: pin, purpose: purpose)
            switch ServerKeyRule.verdict(credential: credentials.load(), savedHost: effects.currentServer?.address,
                                         host: address, offered: pin,
                                         entry: purpose == .secure ? .settingsReplace : .typed) {
            case .serverKeyChanged(let seen):
                step = .failed(.serverKeyChanged(seen: seen), address: address, confirmation: nil)
                return
            case .replace(let old):
                check.replacesKey = old.fingerprint
            case .proceed, .noKey, .differentServer:
                break
            }
            step = .checkingKey(check)
        case .failure(let failure):
            let reason: PairingFailure
            switch failure {
            case .noTLS, .notP256: reason = .noTLS
            case .unreachable: reason = .unreachable
            case .localNetworkDenied: reason = .localNetworkDenied
            case .badAddress: reason = .badAddress
            }
            step = .failed(reason, address: address, confirmation: nil)
        }
    }

    /// "It matches": the code field appears.
    public func keyMatches() {
        guard case .checkingKey(let check) = step else { return }
        step = .enteringCode(check)
    }

    /// "It doesn't match": stop. Nothing was or will be sent.
    public func keyDoesNotMatch() {
        guard case .checkingKey = step else { return }
        step = .keyRejected
    }

    /// The code typed after the key matched: pairs, or secures, pinned to the compared key.
    public func submitCode(_ code: String) async {
        guard case .enteringCode(let check) = step, PairLink.isValidCode(code) else { return }
        switch check.purpose {
        case .pair:
            await begin(address: check.address, port: check.port, code: code, pin: check.pin)
        case .secure:
            await secure(SecureOffer(address: check.address, port: check.port, pin: check.pin, code: code,
                                     replacesKey: check.replacesKey))
        }
    }

    // MARK: - Securing an existing pairing

    /// **Secure this iPhone's connection** for the offered code.
    public func confirmSecure() async {
        guard case .offeringSecure(let offer) = step else { return }
        await secure(offer)
    }

    private func secure(_ offer: SecureOffer) async {
        step = .securing
        // Nothing may stay on plaintext while the pairing is secured.
        effects.stopCurrentClient()
        let outcome = await makeSecurer(offer.address, offer.port)
            .secure(pin: offer.pin, code: offer.code, act: effects.rotationSigner)
        if outcome == .rotated {
            effects.didSecure(address: offer.address, port: offer.port)
            step = .secured
            return
        }
        effects.restartCurrentClient()
        let failure: PairingFailure
        switch outcome {
        case .rotated: return
        case .refused(let reason): failure = .securingRefused(reason)
        case .serverKeyChanged(let seen): failure = .serverKeyChanged(seen: seen)
        case .unreachable, .unauthorized, .nothingToSecure: failure = .unreachable
        case .notSaved: failure = .notSaved
        case .signingCancelled: failure = .signingCancelled
        }
        step = .failed(failure, address: offer.address, confirmation: nil)
    }

    // MARK: - Pairing

    /// Checks the code with the server over TLS pinned to `pin`, then shows the confirmation (D4).
    /// Never uses the code up. A pairing never replaces the key saved for this host (`ServerKeyRule`):
    /// another key there fails here and nothing is sent. `entry`: how `pin` arrived (`.typed`: the
    /// person compared its fingerprint).
    public func begin(address: String, port: UInt16, code: String, pin: ServerPin, entry: KeyEntry = .typed) async {
        server?.close()
        server = nil
        let saved = credentials.load()
        let verdict = ServerKeyRule.verdict(credential: saved, savedHost: effects.currentServer?.address,
                                            host: address, offered: pin, entry: .typed)
        if case .serverKeyChanged(let seen) = verdict {
            step = .failed(.serverKeyChanged(seen: seen), address: address, confirmation: nil)
            return
        }
        var previousKey: String?
        if case .differentServer(let old) = verdict { previousKey = old.fingerprint }
        step = .checking
        let server = makeServer(address, port, pin)
        self.server = server
        // The old token is only ever used against the address this device was paired at. With no
        // saved address there is no old pairing to replace or to tell: never fall back to the new
        // address (a link's), which could be a hostile server asking for the token.
        let current = effects.currentServer
        oldCredential = current == nil ? nil : credentials.load()
        do {
            var offer = try await server.check(code: code, proof: nil)
            var existing = PairingReplacement.none
            if current == nil, saved?.serverPin != nil { existing = .differentServerNoAddress }
            if let old = oldCredential, let current {
                existing = .differentServer(oldAddress: current.address, oldPort: current.port)
                // Prove we know this server, on this socket, without sending the token (D6), and only
                // to a key this device has verified. Otherwise its `knowsDevice` is never asked.
                if Self.mayProve(to: pin, credential: old, entry: entry,
                                 atSavedServer: ServerKeyRule.sameHost(current.address, address) && current.port == port) {
                    let proof = PairingClient.proof(token: old.token, challenge: offer.challenge, code: code)
                    offer = try await server.check(code: code, proof: proof)
                    if offer.knowsDevice == true { existing = .sameServer }
                }
            }
            if name.isEmpty { name = offer.nameHint ?? kindName }
            step = .confirming(PairingConfirmation(address: address, port: port, code: code,
                                                   offer: offer, existing: existing, pin: pin,
                                                   previousKey: previousKey, entry: entry))
        } catch {
            server.close()
            self.server = nil
            step = .failed(Self.failure(error), address: address, confirmation: nil)
        }
    }

    /// **Pair**: redeems the code with the operator's name.
    public func confirm() async {
        guard case .confirming(let confirmation) = step, let server else { return }
        let finalName = name.trimmingCharacters(in: .whitespacesAndNewlines)
        step = .pairing(confirmation)

        // A replace needs the proof socket. If its 60 s are up, the proof is gone: start over
        // rather than pair without replacing.
        if confirmation.existing == .sameServer, !server.isOpen {
            step = .failed(.unreachable, address: confirmation.address, confirmation: confirmation)
            return
        }

        switch confirmation.existing {
        case .none: break
        case .sameServer: effects.stopCurrentClient()
        case .differentServer, .differentServerNoAddress:
            effects.wipeContent()
            effects.stopCurrentClient()
        }

        do {
            let paired = try await server.pair(code: confirmation.code,
                                               name: finalName.isEmpty ? kindName : finalName,
                                               kind: kind,
                                               replace: confirmation.existing == .sameServer)
            if case .differentServer(let oldAddress, let oldPort) = confirmation.existing, let old = oldCredential {
                await effects.unpairFromOldServer(address: oldAddress, port: oldPort, credential: old)
            }
            // Minted over TLS on a socket pinned to this key: secure from the start.
            let credential = DeviceCredential(token: paired.token.value, deviceId: paired.deviceId,
                                              serverId: paired.serverId, name: paired.name,
                                              serverPin: confirmation.pin, tokenSecured: true)
            do { try credentials.save(credential) } catch {
                step = .failed(.notSaved, address: confirmation.address, confirmation: confirmation)
                return
            }
            self.server = nil
            effects.didPair(credential, address: confirmation.address, port: confirmation.port)
            step = .succeeded(name: paired.name)
        } catch {
            // The old credential is untouched; bring the old client back.
            if confirmation.existing != .none { effects.restartCurrentClient() }
            self.server = nil
            step = .failed(Self.failure(error), address: confirmation.address, confirmation: confirmation)
        }
    }

    /// Leaves a failure for the entry screen (address and code stay where the operator typed them).
    public func reset() {
        server?.close()
        server = nil
        step = .idle
    }

    /// The saved pin, when there is one; for a pinless pairing, a key the person verified (the in-app
    /// scanner, Settings, or a typed fingerprint compare) at the saved host and port only, never one
    /// only a link named and never another address or port.
    private static func mayProve(to pin: ServerPin, credential: DeviceCredential, entry: KeyEntry,
                                 atSavedServer: Bool) -> Bool {
        if let saved = credential.serverPin { return saved.matches(pin) }
        return entry != .link && atSavedServer
    }

    private static func failure(_ error: Error) -> PairingFailure {
        switch error as? PairingError {
        case .expired: return .expired
        case .invalid: return .invalid
        case .localNetworkDenied: return .localNetworkDenied
        case .badAddress: return .badAddress
        case .serverKeyChanged(let seen): return .serverKeyChanged(seen: seen)
        case .unreachable, nil: return .unreachable
        }
    }
}
